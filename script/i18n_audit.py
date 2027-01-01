#!/usr/bin/env python3
"""Extract likely user-visible Rust literals for the localization audit.

The application has several UI layers, so a plain grep either misses strings
inside menu/binding builders or returns a large amount of implementation text.
This audit keeps the extraction deterministic and gives each candidate a source
location, UI category, and matching Fluent key when one exists.
"""

from __future__ import annotations

import argparse
import ast
import re
import sys
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path


STRING_RE = re.compile(r'"(?:\\.|[^"\\])*"')
WORD_RE = re.compile(r"[A-Za-z]{3,}")
FTL_KEY_RE = re.compile(r"^([a-z0-9][a-z0-9-]*)\s*=\s*(.*)$")

UI_MARKERS = {
    "ActionButton::new": "ui",
    "BindingDescription::new": "binding",
    "CustomMenuItem::new": "menu",
    "DropdownItem::new": "setting",
    "EditableBinding::new": "binding",
    "FixedBinding::custom": "binding",
    "Menu::new": "menu",
    "RadioButtonItem::text": "ui",
    "Text::new": "ui",
    "Text::new_inline": "ui",
    "render_body_item": "setting",
    "render_dropdown_item": "setting",
    "with_text_label": "ui",
    ".label(": "ui",
    ".paragraph(": "ui",
    ".span(": "ui",
    ".wrappable_text(": "ui",
}

EXCLUDED_PREFIXES = (
    "http://",
    "https://",
    "file://",
    "settings-",
    "toggle-",
    "common-",
    "keybinding-desc-",
    "language-",
    "new-session-",
)


@dataclass(frozen=True)
class Candidate:
    path: str
    line: int
    category: str
    value: str


def unescape_rust_literal(literal: str) -> str:
    # Rust's ordinary quoted strings use the same escape forms needed here.
    # ast.literal_eval also preserves non-ASCII UTF-8 characters, unlike a
    # byte-level unicode_escape decode.
    return ast.literal_eval(literal)


def load_ftl(root: Path) -> tuple[dict[str, str], dict[str, list[str]]]:
    keys: dict[str, str] = {}
    values: dict[str, list[str]] = defaultdict(list)
    for path in (root / "app/i18n/en", root / "app/i18n/zh-CN"):
        for ftl_path in sorted(path.glob("*.ftl")):
            for raw_line in ftl_path.read_text(encoding="utf-8").splitlines():
                match = FTL_KEY_RE.match(raw_line)
                if not match:
                    continue
                key, value = match.groups()
                value = value.strip()
                if ftl_path.parent.name == "en":
                    keys[key] = value
                values[value].append(key)
    return keys, values


def looks_user_visible(value: str) -> bool:
    if len(value) < 2 or not WORD_RE.search(value):
        return False
    if value.startswith(EXCLUDED_PREFIXES):
        return False
    if value in {"macos", "linux", "freebsd", "wasm", "local_tty", "local_fs"}:
        return False
    if value.startswith(("[", "{", "<")):
        return False
    # Binding IDs, context flags, setting paths, and enum-like identifiers are
    # implementation vocabulary even when they appear in a UI builder's nearby
    # context. Human-facing labels usually contain whitespace or punctuation.
    if " " not in value and re.fullmatch(r"[A-Za-z0-9_:/.-]+", value):
        return False
    if value.endswith((" failed", " error", ":?}")):
        return False
    return True


def extract_candidates(root: Path) -> list[Candidate]:
    candidates: list[Candidate] = []
    for path in sorted((root / "app/src").rglob("*.rs")):
        if path.name.endswith("_tests.rs") or "/tests/" in path.as_posix():
            continue
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for index, line in enumerate(lines):
            context = " ".join(lines[max(0, index - 2) : index + 1])
            if "fn search_terms" in context:
                continue
            markers = [(marker, category) for marker, category in UI_MARKERS.items() if marker in context]
            if not markers:
                continue
            category = markers[0][1]
            # Do not treat comments as UI. A literal may still appear after a code comment,
            # so only inspect the part before the first comment delimiter.
            code_line = line.split("//", 1)[0]
            for literal in STRING_RE.findall(code_line):
                value = unescape_rust_literal(literal)
                if looks_user_visible(value):
                    candidates.append(
                        Candidate(str(path.relative_to(root)), index + 1, category, value)
                    )
    return candidates


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()

    root = args.root.resolve()
    _, ftl_values = load_ftl(root)
    candidates = extract_candidates(root)

    grouped: dict[tuple[str, str], list[Candidate]] = defaultdict(list)
    for candidate in candidates:
        grouped[(candidate.category, candidate.value)].append(candidate)

    rows = ["status\tcategory\tvalue\tlocations\tmatching_keys"]
    for (category, value), locations in sorted(grouped.items()):
        location_text = ",".join(f"{item.path}:{item.line}" for item in locations)
        matching_keys = ",".join(sorted(set(ftl_values.get(value, []))))
        status = "already-keyed-value" if matching_keys else "missing-key"
        report_value = value.replace("\\", "\\\\").replace("\t", "\\t").replace("\r", "\\r").replace("\n", "\\n")
        rows.append(f"{status}\t{category}\t{report_value}\t{location_text}\t{matching_keys}")

    output = "\n".join(rows) + "\n"
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(output, encoding="utf-8")
    else:
        sys.stdout.write(output)

    missing = sum(1 for row in rows[1:] if row.startswith("missing-key\t"))
    keyed = len(rows) - 1 - missing
    print(
        f"i18n audit: {len(rows) - 1} candidates, {missing} without an English FTL match, "
        f"{keyed} matching existing values",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
