#!/usr/bin/env python3
"""Checks what the documentation points at (D-154). Usage: python3 -I scripts/check_docs.py

- every decision a file names (D-123) has its entry in docs/decisions/log.md, once;
- every relative link of a Markdown file leads to a file;
- every path of this repository that AGENTS.md or docs/architecture.md names exists.

Standard library only.
"""

import re
import subprocess
import sys
from pathlib import Path

LOG = "docs/decisions/log.md"
# Rules agents follow and the description of what is: a wrong path there misleads them.
PATHS_CHECKED = ("AGENTS.md", "docs/architecture.md")
TEXT = (".rs", ".md", ".mdx", ".sql", ".yml", ".toml", ".py", ".ps1")


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    listed = subprocess.run(
        ["git", "ls-files", "-z"], cwd=root, check=True, capture_output=True
    ).stdout.decode()
    files = [f for f in listed.split("\0") if f.endswith(TEXT)]
    text = {f: (root / f).read_text(encoding="utf-8") for f in files if (root / f).is_file()}
    wrong = []

    entries = re.findall(r"^## (D-\d{3})\b", text[LOG], re.M)
    wrong += [f"{LOG}: {d} has two entries" for d in sorted({d for d in entries if entries.count(d) > 1})]
    for f, t in text.items():
        for n, line in enumerate(t.splitlines(), 1):
            for d in re.findall(r"\bD-\d{3}\b", line):
                if d not in entries:
                    wrong.append(f"{f}:{n}: {d} has no entry in {LOG}: add it there or correct the number")
            if f.endswith(".md") and not f.startswith("site/"):  # there a link is a web address
                for target in re.findall(r"\]\(([^)#\s]+)[^)]*\)", line):
                    if "://" not in target and not target.startswith(("mailto:", "/")):
                        if not (root / f).parent.joinpath(target).exists():
                            wrong.append(f"{f}:{n}: the link {target} leads nowhere: correct it or remove it")
            if f in PATHS_CHECKED:
                for path in re.findall(r"`((?:crates|docs|scripts|testdata|\.github)/[\w./-]+)`", line):
                    if not (root / path).exists():
                        wrong.append(f"{f}:{n}: {path} does not exist: name what replaced it")

    print("\n".join(wrong) or f"documentation: {len(entries)} decisions, links and paths are right")
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
