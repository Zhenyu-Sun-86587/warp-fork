#!/usr/bin/env python3
"""Import Rex's bundled themes into Warp's custom theme directory.

Rex stores its built-in palettes as JSON with sixteen ANSI colors. Warp stores
the same palette as a small YAML document, so this conversion keeps the source
colors intact and derives the surface details from Rex's light/dark metadata.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path


DEFAULT_REX_THEMES = Path(
    "/Applications/Rex.app/Contents/Resources/"
    "SuperUI_SuperDesignTokens.bundle/Contents/Resources/themes.json"
)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", type=Path, default=DEFAULT_REX_THEMES)
    parser.add_argument(
        "--output",
        type=Path,
        default=Path.home() / ".warp-oss" / "themes",
        help="Warp's custom theme directory",
    )
    return parser.parse_args()


def color(value: str) -> str:
    value = value.strip()
    if not value.startswith("#") or len(value) not in (7, 9):
        raise ValueError(f"expected an RGB or RGBA hex color, got {value!r}")
    return value.lower()


def render_theme(theme: dict) -> str:
    source = theme["source"]
    ansi = [color(value) for value in source["ansi"]]
    if len(ansi) != 16:
        raise ValueError(f"theme {theme['id']!r} has {len(ansi)} ANSI colors")

    lines = [
        f"background: '{color(source['background'])}'",
        f"accent: '{color(source['cursor'])}'",
        f"foreground: '{color(source['foreground'])}'",
        f"cursor: '{color(source['cursor'])}'",
        f"details: {'lighter' if theme['appearance'] == 'light' else 'darker'}",
        "terminal_colors:",
        "  normal:",
    ]
    for name, value in zip(
        ("black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"),
        ansi[:8],
    ):
        lines.append(f"    {name}: '{value}'")
    lines.append("  bright:")
    for name, value in zip(
        ("black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"),
        ansi[8:],
    ):
        lines.append(f"    {name}: '{value}'")
    lines.append(f"name: '{theme['name'].replace("'", "''")}'")
    return "\n".join(lines) + "\n"


def main() -> None:
    args = parse_args()
    themes = json.loads(args.input.read_text())
    args.output.mkdir(parents=True, exist_ok=True)
    written = 0
    for theme in themes:
        path = args.output / f"rex-{theme['id']}.yaml"
        path.write_text(render_theme(theme))
        written += 1
    print(f"Imported {written} Rex themes into {args.output}")


if __name__ == "__main__":
    main()
