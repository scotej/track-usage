#!/usr/bin/env python3
"""Keeps prices.json current.

    python3 scripts/update-prices.py            # fetch, check, rewrite if changed
    python3 scripts/update-prices.py --check    # same, but only report

prices.json is the small table track-usage prices tokens with: just the
Claude models, in US dollars per million tokens. This script rebuilds it from
two public sources and only believes what they agree on:

  - Anthropic's own pricing page, which is published as Markdown.
  - LiteLLM's price list, a community-maintained JSON file covering every
    provider, usually updated within hours of a new model appearing.

A model listed by both must have the same prices in both. A model listed by
only one is taken from that one. A model that disappears from both keeps the
price it had, so old usage can still be priced.

It runs unattended, so it is deliberately suspicious. Anything implausible is
left as it was and reported, rather than published. Exit status:

    0  the table is up to date, or was updated cleanly
    2  safe changes were applied, but something needs a person to look
    1  nothing could be done (both sources unreachable, or the result is bad)
"""

import datetime
import json
import pathlib
import re
import sys
import urllib.request

LITELLM = "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json"
OFFICIAL = "https://platform.claude.com/docs/en/about-claude/pricing.md"
TARGET = pathlib.Path(__file__).resolve().parent.parent / "prices.json"

MODEL_ID = re.compile(r"^claude-[a-z0-9.-]{1,60}$")
RATES = ["input", "output", "cache_write_5m", "cache_write_1h", "cache_read"]
# Dollars per million tokens. Nothing Anthropic sells is near this.
CEILING = 2000.0
# An existing price moving by more than this factor is treated as a mistake.
MAX_JUMP = 4.0


# ----- LiteLLM -----

# What each of our fields is called there, per token.
LITELLM_FIELDS = {
    "input": "input_cost_per_token",
    "output": "output_cost_per_token",
    "cache_write_5m": "cache_creation_input_token_cost",
    "cache_write_1h": "cache_creation_input_token_cost_above_1hr",
    "cache_read": "cache_read_input_token_cost",
}
# A long-context tier there looks like input_cost_per_token_above_200k_tokens.
LITELLM_TIER = re.compile(r"^input_cost_per_token_above_(\d+)k_tokens$")


def per_million(value):
    # Stored upstream as dollars per token in floating point; round off the noise.
    return round(float(value) * 1_000_000, 6)


def litellm_rates(entry, tier=""):
    out = {}
    for ours, theirs in LITELLM_FIELDS.items():
        key = f"cache_creation_input_token_cost_above_1hr{tier}" if ours == "cache_write_1h" else theirs + tier
        value = entry.get(key)
        if not isinstance(value, (int, float)) or isinstance(value, bool):
            return None
        out[ours] = per_million(value)
    return out


def from_litellm(data):
    """Claude models sold by Anthropic directly, from LiteLLM's list."""
    models = {}
    for name, entry in data.items():
        if not isinstance(entry, dict) or entry.get("litellm_provider") != "anthropic":
            continue
        if not MODEL_ID.match(name):
            continue
        model = litellm_rates(entry)
        if model is None:
            continue
        thresholds = sorted(int(m.group(1)) for m in map(LITELLM_TIER.match, entry) if m)
        if thresholds:
            long = litellm_rates(entry, f"_above_{thresholds[0]}k_tokens")
            if long is not None:
                model["long"] = {"above": thresholds[0] * 1000, **long}
        fast = (entry.get("provider_specific_entry") or {}).get("fast")
        if isinstance(fast, (int, float)) and not isinstance(fast, bool) and fast > 1:
            model["fast"] = float(fast)
        models[name] = model
    return models


# ----- Anthropic's pricing page -----

# The columns of the main table, by a phrase each heading contains.
OFFICIAL_COLUMNS = {
    "input": "base input",
    "cache_write_5m": "5m cache",
    "cache_write_1h": "1h cache",
    "cache_read": "cache hits",
    "output": "output",
}
PRICE = re.compile(r"\$\s*([0-9]+(?:\.[0-9]+)?)")
MODEL_NAME = re.compile(r"^Claude ([A-Za-z]+) ([0-9]+(?:\.[0-9]+)?)\b")
OVER = re.compile(r"over ([0-9][0-9,]*) tokens")


def cells(line):
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def tables(markdown):
    """Every Markdown table on the page, as (heading cells, list of row cells)."""
    lines = markdown.splitlines()
    i = 0
    while i < len(lines):
        if lines[i].lstrip().startswith("|") and i + 1 < len(lines) and re.match(r"^\s*\|[\s:|-]+\|\s*$", lines[i + 1]):
            heading = cells(lines[i])
            rows = []
            i += 2
            while i < len(lines) and lines[i].lstrip().startswith("|"):
                rows.append(cells(lines[i]))
                i += 1
            yield heading, rows
        else:
            i += 1


def model_id(cell):
    """`Claude Opus 5.5 (...)` becomes `claude-opus-5-5`."""
    match = MODEL_NAME.match(cell)
    if not match:
        return None
    return f"claude-{match.group(1).lower()}-{match.group(2).replace('.', '-')}"


def price_in(cell):
    match = PRICE.search(cell)
    return float(match.group(1)) if match else None


def from_official(markdown):
    """Model prices from Anthropic's pricing page, or {} if it can't be read.

    The page is prose for people, so this only trusts tables whose headings it
    recognises, and gives up on the whole page rather than guess.
    """
    models = {}
    fast_prices = {}
    for heading, rows in tables(markdown):
        lowered = [h.lower() for h in heading]
        columns = {}
        for field, phrase in OFFICIAL_COLUMNS.items():
            hits = [i for i, h in enumerate(lowered) if phrase in h]
            if len(hits) == 1:
                columns[field] = hits[0]
        if len(columns) == len(OFFICIAL_COLUMNS) and not models:
            for row in rows:
                name = model_id(row[0]) if row else None
                if name is None or len(row) < len(heading):
                    continue
                rates = {field: price_in(row[i]) for field, i in columns.items()}
                if any(v is None for v in rates.values()):
                    continue
                over = OVER.search(row[0])
                if over:
                    above = int(over.group(1).replace(",", ""))
                    models.setdefault(name, {})["long"] = {"above": above, **rates}
                else:
                    models.setdefault(name, {}).update(rates)
        elif lowered == ["model", "input", "output"]:
            # The fast-mode table: the same models at a multiple of the price.
            for row in rows:
                name = model_id(row[0]) if row else None
                if name and len(row) == 3 and price_in(row[1]) and price_in(row[2]):
                    fast_prices[name] = (price_in(row[1]), price_in(row[2]))
    # Keep only complete entries.
    models = {name: m for name, m in models.items() if all(f in m for f in RATES)}
    for name, (fast_in, fast_out) in fast_prices.items():
        model = models.get(name)
        if model:
            by_input, by_output = fast_in / model["input"], fast_out / model["output"]
            if by_input > 1 and abs(by_input - by_output) < 0.01:
                model["fast"] = round(by_input, 4)
    return models


# ----- putting them together -----


def close(a, b):
    return abs(a - b) <= 1e-6 * max(abs(a), abs(b), 1.0)


def agree(a, b):
    """Whether two descriptions of a model give the same prices."""
    if not all(close(a[f], b[f]) for f in RATES):
        return False
    if "long" in a and "long" in b:
        if a["long"]["above"] != b["long"]["above"] or not all(close(a["long"][f], b["long"][f]) for f in RATES):
            return False
    if "fast" in a and "fast" in b and not close(a["fast"], b["fast"]):
        return False
    return True


def plausible(model):
    """Reasons to distrust one model's prices."""
    found = []
    tiers = [("", model)] + ([(" (long context)", model["long"])] if "long" in model else [])
    for label, tier in tiers:
        for field in RATES:
            price = tier.get(field)
            if not isinstance(price, (int, float)) or isinstance(price, bool) or not 0 <= price <= CEILING:
                found.append(f"{field}{label} is {price!r}")
        if not found:
            if tier["input"] <= 0 or tier["output"] <= 0:
                found.append(f"input and output{label} must cost something")
            if tier["cache_read"] > tier["input"]:
                found.append(f"a cache read{label} costs more than fresh input")
            if tier["output"] < tier["input"]:
                found.append(f"output{label} is cheaper than input")
    if "long" in model and not (isinstance(model["long"].get("above"), int) and model["long"]["above"] >= 1000):
        found.append("the long-context threshold is missing")
    if "fast" in model and not 1 < model["fast"] <= 20:
        found.append(f"the fast-mode multiplier is {model['fast']!r}")
    return found


def merge(old, litellm, official):
    """The new table, what changed, and what was left alone and why."""
    new = dict(old)
    changes, concerns = [], []
    for name in sorted(set(litellm) | set(official)):
        a, b = litellm.get(name), official.get(name)
        if a and b and not agree(a, b):
            concerns.append(f"{name}: the two sources disagree, so it was left as it is (LiteLLM {a}, Anthropic {b})")
            continue
        # Where both describe it, either can supply a detail the other lacks.
        candidate = {**(b or {}), **(a or {})}
        doubts = plausible(candidate)
        if doubts:
            concerns.append(f"{name}: {'; '.join(doubts)}, so it was left as it is")
            continue
        before = old.get(name)
        if before == candidate:
            continue
        if before:
            jumps = [
                f"{f} from {before[f]} to {candidate[f]}"
                for f in RATES
                if before.get(f) and candidate[f] and max(before[f], candidate[f]) / min(before[f], candidate[f]) > MAX_JUMP
            ]
            if jumps:
                concerns.append(f"{name}: {', '.join(jumps)} is too big a move to publish unseen")
                continue
            changed = [f for f in RATES + ["long", "fast"] if before.get(f) != candidate.get(f)]
            changes.append(f"changed {name}: {', '.join(changed)}")
        else:
            changes.append(f"added {name} (${candidate['input']:g} in, ${candidate['output']:g} out per million)")
        new[name] = candidate
    return dict(sorted(new.items())), changes, concerns


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "track-usage-price-update"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read().decode("utf-8")


def main():
    check_only = "--check" in sys.argv
    current = json.loads(TARGET.read_text()) if TARGET.exists() else {}
    old = current.get("models", {})
    concerns = []

    litellm, official = {}, {}
    try:
        litellm = from_litellm(json.loads(fetch(LITELLM)))
    except Exception as error:  # noqa: BLE001 - any failure means "source unavailable"
        concerns.append(f"LiteLLM's list couldn't be read ({error})")
    try:
        official = from_official(fetch(OFFICIAL))
    except Exception as error:  # noqa: BLE001
        concerns.append(f"Anthropic's pricing page couldn't be fetched ({error})")
    if len(litellm) < 5 and not concerns:
        concerns.append(f"LiteLLM's list only had {len(litellm)} Claude models, which looks wrong")
        litellm = {}
    if len(official) < 5 and not any("Anthropic" in c for c in concerns):
        concerns.append("Anthropic's pricing page couldn't be understood; its layout may have changed")
        official = {}
    if not litellm and not official:
        print("Neither source was usable, so prices.json was left alone:")
        for line in concerns:
            print(f"  - {line}")
        return 1

    new, changes, more = merge(old, litellm, official)
    concerns += more
    for line in changes:
        print(line)
    if concerns:
        print("Needs a look:")
        for line in concerns:
            print(f"  - {line}")
    if not changes:
        print(f"prices.json is up to date ({len(new)} models).")
    elif not check_only:
        table = {
            "about": "Claude model prices in US dollars per million tokens. Generated by scripts/update-prices.py; don't edit by hand.",
            "sources": [OFFICIAL, LITELLM],
            "updated": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d"),
            # Dollars per thousand web searches, and the surcharge for
            # US-only inference. Neither varies by model.
            "web_search": current.get("web_search", 10),
            "us_inference": current.get("us_inference", 1.1),
            "models": new,
        }
        TARGET.write_text(json.dumps(table, indent=2) + "\n")
        print(f"Wrote {TARGET.name}: {len(new)} models.")
    return 2 if concerns else 0


if __name__ == "__main__":
    sys.exit(main())
