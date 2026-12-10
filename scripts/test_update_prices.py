#!/usr/bin/env python3
"""Offline tests for update-prices.py. Run with: python3 scripts/test_update_prices.py

The updater runs on a schedule with nobody watching, so the parts that decide
what gets published are tested here against small made-up inputs. Nothing in
this file touches the network.
"""

import importlib.util
import pathlib
import unittest

path = pathlib.Path(__file__).with_name("update-prices.py")
spec = importlib.util.spec_from_file_location("update_prices", path)
up = importlib.util.module_from_spec(spec)
spec.loader.exec_module(up)

OPUS = {"input": 4.0, "output": 20.0, "cache_write_5m": 5.0, "cache_write_1h": 8.0, "cache_read": 0.2}

LITELLM = {
    "claude-opus-5-5": {
        "litellm_provider": "anthropic",
        "input_cost_per_token": 4e-06,
        "output_cost_per_token": 2e-05,
        "cache_creation_input_token_cost": 5e-06,
        "cache_creation_input_token_cost_above_1hr": 8e-06,
        "cache_read_input_token_cost": 2e-07,
        "provider_specific_entry": {"fast": 2, "us": 1.1},
    },
    "claude-haiku-5-5": {
        "litellm_provider": "anthropic",
        "input_cost_per_token": 1e-07,
        "output_cost_per_token": 5e-07,
        "cache_creation_input_token_cost": 1.25e-07,
        "cache_creation_input_token_cost_above_1hr": 2e-07,
        "cache_read_input_token_cost": 1e-08,
        "input_cost_per_token_above_100k_tokens": 5e-07,
        "output_cost_per_token_above_100k_tokens": 2.5e-06,
        "cache_creation_input_token_cost_above_100k_tokens": 6.25e-07,
        "cache_creation_input_token_cost_above_1hr_above_100k_tokens": 1e-06,
        "cache_read_input_token_cost_above_100k_tokens": 5e-08,
    },
    # Not Anthropic's own listing, not a Claude id, and incomplete: all ignored.
    "anthropic.claude-opus-5-5": {"litellm_provider": "bedrock", "input_cost_per_token": 1, "output_cost_per_token": 1},
    "gpt-9": {"litellm_provider": "anthropic", "input_cost_per_token": 1, "output_cost_per_token": 1},
    "claude-half-1": {"litellm_provider": "anthropic", "input_cost_per_token": 1e-06},
    "sample_spec": {"note": "not a model"},
}

OFFICIAL = """
## Model pricing

Some words first.

| Model | Base input tokens | 5m cache writes | 1h cache writes | Cache hits and refreshes | Output tokens |
| --- | --- | --- | --- | --- | --- |
| Claude Opus 5.5 | $4 / MTok | $5 / MTok | $8 / MTok | $0.20 / MTok<sup>2</sup> | $20 / MTok |
| Claude Mythos 5.2 ([limited availability](https://example.com/a)) | $8 / MTok | $10 / MTok | $16 / MTok | $0.20 / MTok<sup>1</sup> | $40 / MTok |
| Claude Haiku 5.5 (for prompts up to 100,000 tokens) | $0.10 / MTok | $0.125 / MTok | $0.20 / MTok | $0.01 / MTok | $0.50 / MTok |
| Claude Haiku 5.5 (for prompts over 100,000 tokens) | $0.50 / MTok | $0.625 / MTok | $1 / MTok | $0.05 / MTok | $2.50 / MTok |
| Something else entirely | $1 / MTok | $1 / MTok | $1 / MTok | $1 / MTok | $1 / MTok |
| Claude Broken 1 | call us | $1 / MTok | $1 / MTok | $1 / MTok | $1 / MTok |

### Fast mode pricing

| Model | Input | Output |
| --- | --- | --- |
| Claude Opus 5.5 | $8 USD / MTok | $40 USD / MTok |
| Claude Mythos 5.2 | $16 USD / MTok | $90 USD / MTok |

### Batch processing

| Model | Batch input | Batch output |
| --- | --- | --- |
| Claude Opus 5.5 | $2 / MTok | $10 / MTok |
"""


class Sources(unittest.TestCase):
    def test_litellm(self):
        models = up.from_litellm(LITELLM)
        self.assertEqual(sorted(models), ["claude-haiku-5-5", "claude-opus-5-5"])
        self.assertEqual(models["claude-opus-5-5"], {**OPUS, "fast": 2.0})
        self.assertEqual(models["claude-haiku-5-5"]["long"]["above"], 100_000)
        self.assertEqual(models["claude-haiku-5-5"]["long"]["cache_write_1h"], 1.0)
        self.assertNotIn("fast", models["claude-haiku-5-5"])

    def test_official_page(self):
        models = up.from_official(OFFICIAL)
        self.assertEqual(sorted(models), ["claude-haiku-5-5", "claude-mythos-5-2", "claude-opus-5-5"])
        self.assertEqual(models["claude-opus-5-5"], {**OPUS, "fast": 2.0})
        self.assertEqual(models["claude-haiku-5-5"]["input"], 0.1)
        self.assertEqual(models["claude-haiku-5-5"]["long"], {"above": 100_000, "input": 0.5, "output": 2.5, "cache_write_5m": 0.625, "cache_write_1h": 1.0, "cache_read": 0.05})
        # Its fast-mode row isn't a clean multiple, so no multiplier is claimed.
        self.assertNotIn("fast", models["claude-mythos-5-2"])

    def test_a_page_that_changed_shape_yields_nothing(self):
        self.assertEqual(up.from_official("# Pricing\n\nNow see our new pricing app."), {})
        renamed = OFFICIAL.replace("Base input tokens", "Prompt tokens")
        self.assertEqual(up.from_official(renamed), {})


class Merging(unittest.TestCase):
    def test_agreeing_sources_are_combined(self):
        new, changes, concerns = up.merge({}, up.from_litellm(LITELLM), up.from_official(OFFICIAL))
        self.assertEqual(sorted(new), ["claude-haiku-5-5", "claude-mythos-5-2", "claude-opus-5-5"])
        self.assertEqual(len(changes), 3)
        self.assertEqual(concerns, [])
        # Running again with the result changes nothing.
        again, changes, concerns = up.merge(new, up.from_litellm(LITELLM), up.from_official(OFFICIAL))
        self.assertEqual((again, changes, concerns), (new, [], []))

    def test_a_disagreement_leaves_that_model_alone(self):
        old = {"claude-opus-5-5": dict(OPUS)}
        official = {"claude-opus-5-5": {**OPUS, "output": 25.0}, "claude-new-1": dict(OPUS)}
        new, changes, concerns = up.merge(old, {"claude-opus-5-5": {**OPUS, "output": 22.0}}, official)
        self.assertEqual(new["claude-opus-5-5"], OPUS)
        self.assertIn("claude-new-1", new)
        self.assertEqual(changes, ["added claude-new-1 ($4 in, $20 out per million)"])
        self.assertEqual(len(concerns), 1)
        self.assertIn("disagree", concerns[0])

    def test_nothing_is_ever_deleted(self):
        old = {"claude-retired-1": dict(OPUS)}
        new, changes, concerns = up.merge(old, {"claude-opus-5-5": dict(OPUS)}, {})
        self.assertEqual(sorted(new), ["claude-opus-5-5", "claude-retired-1"])
        self.assertEqual(concerns, [])

    def test_implausible_prices_are_refused(self):
        bad = {
            "claude-negative-1": {**OPUS, "input": -4.0},
            "claude-free-1": {**OPUS, "output": 0.0},
            "claude-units-1": {**OPUS, "input": 4_000_000.0, "output": 20_000_000.0},
            "claude-backwards-1": {**OPUS, "cache_read": 9.0},
            "claude-cheapout-1": {**OPUS, "output": 1.0},
            "claude-text-1": {**OPUS, "cache_write_1h": "eight"},
            "claude-fast-1": {**OPUS, "fast": 400.0},
            "claude-tier-1": {**OPUS, "long": {**OPUS, "above": 0}},
        }
        new, changes, concerns = up.merge({}, bad, {})
        self.assertEqual((new, changes), ({}, []))
        self.assertEqual(len(concerns), len(bad))

    def test_a_wild_jump_in_an_existing_price_is_held_back(self):
        old = {"claude-opus-5-5": dict(OPUS)}
        new, changes, concerns = up.merge(old, {"claude-opus-5-5": {**OPUS, "input": 0.4, "cache_read": 0.02}}, {})
        self.assertEqual(new, old)
        self.assertEqual(changes, [])
        self.assertIn("too big a move", concerns[0])
        # An ordinary price cut goes through.
        new, changes, concerns = up.merge(old, {"claude-opus-5-5": {**OPUS, "input": 3.0}}, {})
        self.assertEqual(new["claude-opus-5-5"]["input"], 3.0)
        self.assertEqual((changes, concerns), (["changed claude-opus-5-5: input"], []))

    def test_either_source_can_supply_what_the_other_lacks(self):
        litellm = {"claude-opus-5-5": dict(OPUS)}
        official = {"claude-opus-5-5": {**OPUS, "fast": 2.0}}
        new, _, concerns = up.merge({}, litellm, official)
        self.assertEqual(new["claude-opus-5-5"]["fast"], 2.0)
        self.assertEqual(concerns, [])


class Published(unittest.TestCase):
    def test_the_table_in_the_repo_passes_its_own_checks(self):
        import json

        table = json.loads(up.TARGET.read_text())
        self.assertRegex(table["updated"], r"^\d{4}-\d{2}-\d{2}$")
        self.assertGreaterEqual(len(table["models"]), 10)
        for name, model in table["models"].items():
            self.assertRegex(name, up.MODEL_ID)
            self.assertEqual(up.plausible(model), [], name)


if __name__ == "__main__":
    unittest.main()
