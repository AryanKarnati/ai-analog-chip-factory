#!/usr/bin/env python3
"""Compare two result files: JSON with nested numbers and lists, or NumPy .npz archives.

Usage:
  compare_to_reference.py --a FILE --b FILE [--rtol R] [--atol A]

A number matches when |a - b| <= atol + rtol * |b|. Both zero by default, so the comparison is exact.
Non-numbers must be equal. .npz files need numpy; without it the tool says so and stops.
Prints {"ok", "numbers", "max_abs_error", "max_rel_error", "first_mismatch", "mismatches", ...}.
ok is true when everything matches. first_mismatch is a path such as "items[3].value".
"""
import argparse
import json
import math
import sys
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


class Comparer:
    def __init__(self, rtol: float, atol: float):
        self.rtol, self.atol = rtol, atol
        self.numbers = 0
        self.max_abs = 0.0
        self.max_rel = 0.0
        self.mismatches: list[str] = []

    def mismatch(self, path: str, why: str) -> None:
        self.mismatches.append(f"{path or '(root)'}: {why}")

    @staticmethod
    def is_num(x) -> bool:
        return isinstance(x, (int, float)) and not isinstance(x, bool)

    def walk(self, a, b, path: str = "") -> None:
        if isinstance(a, dict) and isinstance(b, dict):
            for k in sorted(set(a) | set(b), key=str):
                sub = f"{path}.{k}" if path else str(k)
                if k not in a or k not in b:
                    self.mismatch(sub, "present in only one file")
                else:
                    self.walk(a[k], b[k], sub)
        elif isinstance(a, list) and isinstance(b, list):
            if len(a) != len(b):
                self.mismatch(path, f"length {len(a)} vs {len(b)}")
            for i, (x, y) in enumerate(zip(a, b)):
                self.walk(x, y, f"{path}[{i}]")
        elif self.is_num(a) and self.is_num(b):
            self.number(float(a), float(b), path)
        elif a != b:
            self.mismatch(path, f"{a!r} vs {b!r}")

    def number(self, a: float, b: float, path: str) -> None:
        self.numbers += 1
        if math.isnan(a) or math.isnan(b):
            if math.isnan(a) and math.isnan(b):
                return
            self.mismatch(path, f"{a} vs {b}")
            return
        diff = abs(a - b)
        self.max_abs = max(self.max_abs, diff)
        if b != 0:
            self.max_rel = max(self.max_rel, diff / abs(b))
        elif diff > 0:
            self.max_rel = math.inf
        if diff > self.atol + self.rtol * abs(b):
            self.mismatch(path, f"{a} vs {b} (difference {diff:g})")


def load_npz(path: Path) -> dict:
    import numpy as np  # imported here so the JSON path needs no numpy
    with np.load(path) as z:
        return {k: z[k].tolist() for k in z.files}


def main() -> None:
    ap = argparse.ArgumentParser(description="Compare two JSON or .npz result files within a tolerance.")
    ap.add_argument("--a", required=True)
    ap.add_argument("--b", required=True, help="the reference; relative errors are taken against it")
    ap.add_argument("--rtol", type=float, default=0.0, help="relative tolerance (default 0: exact)")
    ap.add_argument("--atol", type=float, default=0.0, help="absolute tolerance (default 0: exact)")
    args = ap.parse_args()

    loaded = []
    for name in (args.a, args.b):
        p = Path(name)
        if not p.is_file():
            emit({"ok": False, "error": f"file not found: {name}"}, 1)
        if p.suffix == ".npz":
            try:
                loaded.append(load_npz(p))
            except ImportError:
                emit({"ok": False, "error": "numpy is not installed, so .npz files cannot be compared"}, 2)
        else:
            try:
                loaded.append(json.loads(p.read_text()))
            except json.JSONDecodeError as e:
                emit({"ok": False, "error": f"{name} is not JSON: {e}"}, 1)

    cmp = Comparer(args.rtol, args.atol)
    cmp.walk(loaded[0], loaded[1])
    max_rel = None if math.isinf(cmp.max_rel) else cmp.max_rel
    emit({
        "ok": not cmp.mismatches,
        "numbers": cmp.numbers,
        "max_abs_error": cmp.max_abs,
        "max_rel_error": max_rel,
        "mismatches": len(cmp.mismatches),
        "first_mismatch": cmp.mismatches[0] if cmp.mismatches else None,
        "rtol": args.rtol,
        "atol": args.atol,
    }, 0 if not cmp.mismatches else 1)


if __name__ == "__main__":
    main()
