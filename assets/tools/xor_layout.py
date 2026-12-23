#!/usr/bin/env python3
"""XOR two GDSII layouts layer by layer with KLayout and count what differs.

Usage:
  xor_layout.py --a A.gds --b B.gds [--tolerance UM]

Every layer present in either file is XORed on the flattened top cells. With --tolerance, slivers
thinner than twice the tolerance (in microns) are ignored. Prints
{"ok", "differences", "by_layer": {"layer/datatype": count}}; ok is true when nothing differs.
"""
import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

KLAYOUT_SCRIPT = r'''
import json
import pya

la = pya.Layout()
la.read(xor_a)
lb = pya.Layout()
lb.read(xor_b)
tol_um = float(xor_tol)
dbu = la.dbu

def flat(layout, layer, dt):
    idx = layout.find_layer(layer, dt)
    region = pya.Region()
    if idx is None:
        return region
    for top in layout.top_cells():
        region += pya.Region(top.begin_shapes_rec(idx))
    return region

layers = set()
for lay in (la, lb):
    for info in lay.layer_infos():
        layers.add((info.layer, info.datatype))

by_layer = {}
total = 0
for layer, dt in sorted(layers):
    ra = flat(la, layer, dt)
    rb = flat(lb, layer, dt)
    diff = ra ^ rb
    if tol_um > 0:
        diff = diff.sized(-int(round(tol_um / dbu)))
    n = diff.count()
    if n:
        by_layer["%d/%d" % (layer, dt)] = n
        total += n

with open(xor_out, "w") as f:
    json.dump({"differences": total, "by_layer": by_layer}, f)
'''


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    ap = argparse.ArgumentParser(description="XOR two GDSII files layer by layer and count the differences.")
    ap.add_argument("--a", required=True, help="first GDSII file")
    ap.add_argument("--b", required=True, help="second GDSII file")
    ap.add_argument("--tolerance", type=float, default=0.0, help="ignore slivers thinner than 2x this, in microns")
    ap.add_argument("--timeout", type=float, default=900.0)
    args = ap.parse_args()

    if shutil.which("klayout") is None:
        emit({"ok": False, "error": "klayout not found"}, 2)
    a, b = Path(args.a).resolve(), Path(args.b).resolve()
    for p in (a, b):
        if not p.is_file():
            emit({"ok": False, "error": f"layout not found: {p}"}, 1)
    if args.tolerance < 0:
        emit({"ok": False, "error": "--tolerance must be zero or positive"}, 1)

    with tempfile.TemporaryDirectory(prefix="xor-layout-") as tmp:
        script = Path(tmp) / "xor.py"
        out = Path(tmp) / "result.json"
        script.write_text(KLAYOUT_SCRIPT)
        cmd = ["klayout", "-b", "-r", str(script),
               "-rd", f"xor_a={a}", "-rd", f"xor_b={b}",
               "-rd", f"xor_tol={args.tolerance}", "-rd", f"xor_out={out}"]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout, cwd=tmp)
        except subprocess.TimeoutExpired:
            emit({"ok": False, "error": f"klayout timed out after {args.timeout:g} s"}, 1)
        if proc.returncode != 0 or not out.exists():
            tail = (proc.stdout + proc.stderr).strip().splitlines()[-5:]
            emit({"ok": False, "error": "klayout did not finish the XOR", "log_tail": tail}, 1)
        result = json.loads(out.read_text())

    clean = result["differences"] == 0
    emit({"ok": clean, **result}, 0 if clean else 1)


if __name__ == "__main__":
    main()
