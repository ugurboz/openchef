"""Lets dist's PowerShell installer update an OpenChef that is running (#693).

Usage: python3 scripts/patch_installer.py target/distrib/openchef-installer.ps1

Puts scripts/replace_running.ps1 in place of the line that copies the program. Fails when
that line is not there exactly once (a new dist version), so no release ships unpatched.
"""

import sys
from pathlib import Path

COPY = '\n    Copy-Item "$bin_path" -Destination "$dest_dir" -ErrorAction Stop\n'


def patch(script: str, replacement: str) -> str:
    found = script.count(COPY)
    if found != 1:
        raise SystemExit(f"expected the copy line once in the installer, found {found}")
    return script.replace(COPY, "\n" + replacement)


if __name__ == "__main__":
    installer = Path(sys.argv[1])
    snippet = Path(__file__).with_name("replace_running.ps1").read_bytes().decode()
    # Bytes: the installer keeps its line ends.
    installer.write_bytes(patch(installer.read_bytes().decode(), snippet).encode())
