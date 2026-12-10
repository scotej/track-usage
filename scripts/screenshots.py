#!/usr/bin/env python3
"""Regenerates the pictures in assets/ from what the binary really prints.

    cargo build --release && python3 scripts/screenshots.py

Each picture is track-usage's actual output, colour codes and all, drawn as
an SVG terminal window. The numbers are the built-in sample data, and it all
runs in a throwaway home directory, so nothing here reads your own usage.
"""

import json
import os
import pathlib
import subprocess
import tempfile
from xml.sax.saxutils import escape

ROOT = pathlib.Path(__file__).resolve().parent.parent
BINARY = ROOT / "target" / "release" / "track-usage"
ASSETS = ROOT / "assets"

CELL_W = 8.4
CELL_H = 21
FONT_SIZE = 14
PAD_X = 26
PAD_Y = 20
TITLE_BAR = 38
FONT = "ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, 'DejaVu Sans Mono', 'Liberation Mono', monospace"

BACKGROUND = "#0d1117"
BORDER = "#30363d"
TEXT = "#c9d1d9"
BRIGHT = "#f0f6fc"
DIM = "#768390"
COLOURS = {
    31: "#f47067",
    32: "#57ab5a",
    33: "#c69026",
    35: "#b083f0",
    36: "#39c5cf",
}


def parse(text):
    """Splits ANSI text into rows of (character, colour, bold) cells."""
    rows = []
    for line in text.split("\n"):
        cells, colour, bold, dim = [], None, False, False
        i = 0
        while i < len(line):
            if line[i] == "\x1b":
                end = i + 2
                while end < len(line) and not line[end].isalpha():
                    end += 1
                if line[end] == "m":
                    for code in (line[i + 2 : end] or "0").split(";"):
                        code = int(code)
                        if code == 0:
                            colour, bold, dim = None, False, False
                        elif code == 1:
                            bold = True
                        elif code == 2:
                            dim = True
                        elif code in COLOURS:
                            colour = COLOURS[code]
                i = end + 1
                continue
            fill = colour or (DIM if dim else BRIGHT if bold else TEXT)
            cells.append((line[i], fill, bold))
            i += 1
        rows.append(cells)
    return rows


def shape(char, x, y, fill):
    """Draws the glyphs that fonts disagree about, so borders always join up."""
    mid_x, mid_y = x + CELL_W / 2, y + CELL_H / 2
    right, bottom = x + CELL_W, y + CELL_H
    line = f'stroke="{fill}" stroke-width="1.2" fill="none" stroke-linecap="square"'
    r = 4.5
    if char == "─":
        return f'<path d="M{x:.1f} {mid_y:.1f}H{right:.1f}" {line}/>'
    if char == "│":
        return f'<path d="M{mid_x:.1f} {y:.1f}V{bottom:.1f}" {line}/>'
    if char == "╭":
        return f'<path d="M{mid_x:.1f} {bottom:.1f}V{mid_y + r:.1f}Q{mid_x:.1f} {mid_y:.1f} {mid_x + r:.1f} {mid_y:.1f}H{right:.1f}" {line}/>'
    if char == "╮":
        return f'<path d="M{x:.1f} {mid_y:.1f}H{mid_x - r:.1f}Q{mid_x:.1f} {mid_y:.1f} {mid_x:.1f} {mid_y + r:.1f}V{bottom:.1f}" {line}/>'
    if char == "╰":
        return f'<path d="M{mid_x:.1f} {y:.1f}V{mid_y - r:.1f}Q{mid_x:.1f} {mid_y:.1f} {mid_x + r:.1f} {mid_y:.1f}H{right:.1f}" {line}/>'
    if char == "╯":
        return f'<path d="M{x:.1f} {mid_y:.1f}H{mid_x - r:.1f}Q{mid_x:.1f} {mid_y:.1f} {mid_x:.1f} {mid_y - r:.1f}V{y:.1f}" {line}/>'
    if char == "●":
        return f'<circle cx="{mid_x:.1f}" cy="{mid_y:.1f}" r="3.6" fill="{fill}"/>'
    if char == "○":
        return f'<circle cx="{mid_x:.1f}" cy="{mid_y:.1f}" r="3.2" fill="none" stroke="{fill}" stroke-width="1.2"/>'
    if char == "▏":
        return f'<rect x="{x:.1f}" y="{y + 3:.1f}" width="1.6" height="{CELL_H - 6}" fill="{fill}"/>'
    return None


def window(rows, title, columns=None):
    columns = columns or max(len(row) for row in rows)
    width = PAD_X * 2 + columns * CELL_W
    height = TITLE_BAR + PAD_Y * 2 + len(rows) * CELL_H - 6
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width:.0f}" height="{height:.0f}" '
        f'viewBox="0 0 {width:.0f} {height:.0f}" role="img" aria-label="{escape(title)}">',
        f'<rect x="0.5" y="0.5" width="{width - 1:.0f}" height="{height - 1:.0f}" rx="11" '
        f'fill="{BACKGROUND}" stroke="{BORDER}"/>',
        f'<path d="M1 {TITLE_BAR}.5H{width - 1:.0f}" stroke="{BORDER}"/>',
    ]
    for i, dot in enumerate(["#f47067", "#c69026", "#57ab5a"]):
        out.append(f'<circle cx="{22 + i * 19}" cy="{TITLE_BAR / 2 + 0.5}" r="5.5" fill="{dot}"/>')
    out.append(
        f'<text x="{width / 2:.0f}" y="{TITLE_BAR / 2 + 5}" text-anchor="middle" fill="{DIM}" '
        f'font-family="{FONT}" font-size="13">{escape(title)}</text>'
    )
    out.append(f'<g font-family="{FONT}" font-size="{FONT_SIZE}" style="white-space:pre" xml:space="preserve">')
    for row_index, cells in enumerate(rows):
        y = TITLE_BAR + PAD_Y + row_index * CELL_H
        column = 0
        while column < len(cells):
            char, fill, bold = cells[column]
            x = PAD_X + column * CELL_W
            drawn = shape(char, x, y, fill)
            if drawn:
                out.append(drawn)
                column += 1
                continue
            if char == " ":
                column += 1
                continue
            # Gather a run of plain text in the same style, up to the next gap.
            end = column
            while (
                end < len(cells)
                and cells[end][1:] == (fill, bold)
                and cells[end][0] != " "
                and shape(cells[end][0], 0, 0, fill) is None
            ):
                end += 1
            run = "".join(cell[0] for cell in cells[column:end])
            weight = ' font-weight="600"' if bold else ""
            # textLength pins every run to the character grid, whatever
            # monospace font the reader's browser ends up using.
            out.append(
                f'<text x="{x:.1f}" y="{y + 15:.1f}" fill="{fill}"{weight} '
                f'textLength="{len(run) * CELL_W:.1f}" lengthAdjust="spacing">{escape(run)}</text>'
            )
            column = end
    out.append("</g></svg>")
    return "\n".join(out) + "\n"


def run(home, *args):
    env = {"HOME": str(home), "PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8", "TZ": "UTC"}
    result = subprocess.run([str(BINARY), *args], env=env, capture_output=True, text=True, check=True)
    return result.stdout.rstrip("\n")


def configure(home, **settings):
    path = home / ".config" / "track-usage" / "config.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(settings))


def main():
    if not BINARY.exists():
        raise SystemExit("Build first: cargo build --release")
    ASSETS.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        home = pathlib.Path(tmp)
        # A cached rate, so the samples can show a converted currency offline.
        state = home / ".local" / "state" / "track-usage"
        state.mkdir(parents=True)
        (state / "rates.json").write_text(json.dumps({"rates": {"USD": 1, "AUD": 1.5162, "EUR": 0.9191}}))

        dim = "\x1b[2m{}\x1b[0m".format
        default = run(home, "preview", "--color")
        configure(
            home,
            panels=["model", "context", "5h", "spend", "dir"],
            currency="AUD",
            limits="used",
            separator="dot",
            path="name",
        )
        custom = run(home, "preview", "--color")
        hero = "\n".join(
            [
                dim("# out of the box"),
                default,
                "",
                dim("# after a minute in the control panel: your panels, your order, your currency"),
                custom,
            ]
        )
        (ASSETS / "statusline.svg").write_text(window(parse(hero), "track-usage"))

        # The control panel, as it looks once installed, with the cursor on
        # the 5-hour limit.
        os.makedirs(home / ".claude", exist_ok=True)
        subprocess.run(
            [str(BINARY), "install"], env={"HOME": str(home), "PATH": "/usr/bin:/bin"}, capture_output=True, check=True
        )
        configure(home, currency="AUD")
        panel = run(home, "__frame", "96x27", "jj")
        (ASSETS / "panel.svg").write_text(window(parse(panel), "track-usage", columns=96))

    for name in ["statusline.svg", "panel.svg"]:
        print(f"wrote assets/{name}")


if __name__ == "__main__":
    main()
