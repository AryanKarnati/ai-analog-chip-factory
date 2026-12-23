#!/usr/bin/env python3
"""Check files against a manifest of sha256 checksums.

Usage:
  compare_checksum.py --manifest manifest.json [--root DIR]

The manifest maps relative paths to sha256 hex strings ({"outputs/a.gds": "ab12..."}).
Paths are resolved against --root (default: the manifest's own folder).
Prints {"ok", "checked", "mismatches": [{"path", "expected", "actual", "reason"}]}.
ok is true when every listed file exists and matches.
"""
import argparse
import hashlib
import json
import sys
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> None:
    ap = argparse.ArgumentParser(description="Compare files with a manifest of sha256 checksums.")
    ap.add_argument("--manifest", required=True)
    ap.add_argument("--root", default=None, help="folder the manifest paths are relative to (default: the manifest's folder)")
    args = ap.parse_args()

    manifest = Path(args.manifest).resolve()
    if not manifest.is_file():
        emit({"ok": False, "error": f"manifest not found: {args.manifest}"}, 1)
    try:
        listed = json.loads(manifest.read_text())
    except json.JSONDecodeError as e:
        emit({"ok": False, "error": f"manifest is not JSON: {e}"}, 1)
    if not isinstance(listed, dict):
        emit({"ok": False, "error": "manifest must be an object of {path: sha256}"}, 1)
    root = Path(args.root).resolve() if args.root else manifest.parent

    mismatches = []
    for rel, expected in sorted(listed.items()):
        path = root / rel
        if not path.is_file():
            mismatches.append({"path": rel, "expected": expected, "actual": None, "reason": "missing"})
            continue
        actual = sha256(path)
        if actual != expected:
            mismatches.append({"path": rel, "expected": expected, "actual": actual, "reason": "checksum differs"})
    emit({"ok": not mismatches, "checked": len(listed), "mismatches": mismatches}, 0 if not mismatches else 1)


if __name__ == "__main__":
    main()
