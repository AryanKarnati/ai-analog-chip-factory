#!/usr/bin/env python3
"""Split test items into an open part and a hidden part with a seeded draw.

Usage:
  seal_tests.py --items FILE --seed N [--hidden-share 0.3] --out DIR

FILE is a JSON list of items (any JSON values). The same seed, share and items always give the
same two files, byte for byte. Writes DIR/open.json and DIR/hidden.json, each keeping the
original order of its items. Prints {"ok", "open", "hidden", "open_path", "hidden_path", "seed"}.
"""
import argparse
import json
import math
import random
import sys
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    ap = argparse.ArgumentParser(description="Seal a share of test items away with a seeded draw.")
    ap.add_argument("--items", required=True, help="JSON list of test items")
    ap.add_argument("--seed", required=True, type=int)
    ap.add_argument("--hidden-share", type=float, default=0.3, help="fraction of items kept hidden (default 0.3)")
    ap.add_argument("--out", required=True, help="folder for open.json and hidden.json")
    args = ap.parse_args()

    src = Path(args.items)
    if not src.is_file():
        emit({"ok": False, "error": f"items file not found: {args.items}"}, 1)
    try:
        items = json.loads(src.read_text())
    except json.JSONDecodeError as e:
        emit({"ok": False, "error": f"items file is not JSON: {e}"}, 1)
    if not isinstance(items, list):
        emit({"ok": False, "error": "items must be a JSON list"}, 1)
    if not 0 <= args.hidden_share <= 1:
        emit({"ok": False, "error": "--hidden-share must be between 0 and 1"}, 1)

    n = len(items)
    n_hidden = min(n, max(0, math.floor(args.hidden_share * n + 0.5)))
    order = list(range(n))
    random.Random(args.seed).shuffle(order)
    hidden_idx = set(order[:n_hidden])

    open_items = [x for i, x in enumerate(items) if i not in hidden_idx]
    hidden_items = [x for i, x in enumerate(items) if i in hidden_idx]

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    open_path, hidden_path = out / "open.json", out / "hidden.json"
    open_path.write_text(json.dumps(open_items, indent=2) + "\n")
    hidden_path.write_text(json.dumps(hidden_items, indent=2) + "\n")
    emit({"ok": True, "seed": args.seed, "open": len(open_items), "hidden": len(hidden_items),
          "open_path": str(open_path), "hidden_path": str(hidden_path)})


if __name__ == "__main__":
    main()
