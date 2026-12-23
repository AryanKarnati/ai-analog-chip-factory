#!/usr/bin/env python3
"""Find how long a node takes to settle to its final value, from an ngspice transient.

Usage:
  check_settling.py --netlist FILE --node NAME --final V --tol FRAC [--tstop T] [--timeout S]

The netlist must have a .tran card, or --tstop must be given (then any .tran card is replaced).
The node is written with wrdata; settling time is the last moment the node leaves the band
|v - final| <= tol * |final|, i.e. the first time after which it stays inside for good.
Prints {"ok", "settling_s", ...}. ok is false when the node never settles before the end.
"""
import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def build_netlist(text: str, node: str, out_file: Path, tstop: float | None) -> str:
    lines = text.splitlines()
    if tstop is not None:
        lines = [l for l in lines if not l.strip().lower().startswith(".tran")]
        lines.append(f".tran {tstop / 1000:.6g} {tstop:.6g}")
    elif not any(l.strip().lower().startswith(".tran") for l in lines):
        return ""
    control = [".control", "run", f"wrdata {out_file} time v({node})", ".endc"]
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].strip().lower() == ".end":
            return "\n".join(lines[:i] + control + lines[i:]) + "\n"
    return "\n".join(lines + control + [".end"]) + "\n"


SUFFIXES = {"f": 1e-15, "p": 1e-12, "n": 1e-9, "u": 1e-6, "m": 1e-3, "k": 1e3, "meg": 1e6, "g": 1e9, "t": 1e12}


def spice_number(text: str) -> float:
    """Read a number with an optional SPICE suffix, e.g. 5m, 10u, 2meg."""
    t = text.strip().lower()
    for suffix in sorted(SUFFIXES, key=len, reverse=True):
        if t.endswith(suffix) and len(t) > len(suffix):
            try:
                return float(t[: -len(suffix)]) * SUFFIXES[suffix]
            except ValueError:
                break
    return float(t)


def read_wave(path: Path) -> list[tuple[float, float]]:
    """wrdata writes the time column once per vector; the first column is time and the last is the node."""
    rows = []
    for line in path.read_text().splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        try:
            rows.append((float(parts[0]), float(parts[-1])))
        except ValueError:
            continue
    return rows


def main() -> None:
    ap = argparse.ArgumentParser(description="Measure the settling time of a node in an ngspice transient.")
    ap.add_argument("--netlist", required=True)
    ap.add_argument("--node", required=True, help="node name to watch, e.g. out")
    ap.add_argument("--final", required=True, type=float, help="final value in volts")
    ap.add_argument("--tol", required=True, type=float, help="allowed error as a fraction, e.g. 0.01 for 1 percent")
    ap.add_argument("--tstop", type=spice_number, default=None,
                    help="stop time in seconds, SPICE suffixes allowed, e.g. 5m (replaces the .tran card)")
    ap.add_argument("--timeout", type=float, default=600.0)
    args = ap.parse_args()

    if shutil.which("ngspice") is None:
        emit({"ok": False, "error": "ngspice not found"}, 2)
    net = Path(args.netlist).resolve()
    if not net.is_file():
        emit({"ok": False, "error": f"netlist not found: {args.netlist}"}, 1)
    if args.tol < 0:
        emit({"ok": False, "error": "--tol must be zero or positive"}, 1)

    with tempfile.TemporaryDirectory(prefix="settling-") as tmp:
        wave = Path(tmp) / "node.dat"
        text = build_netlist(net.read_text(), args.node, wave, args.tstop)
        if not text:
            emit({"ok": False, "error": "the netlist has no .tran card; give --tstop"}, 1)
        cir = Path(tmp) / "settling.cir"
        cir.write_text(text)
        try:
            proc = subprocess.run(["ngspice", "-b", str(cir)], cwd=net.parent,
                                  capture_output=True, text=True, timeout=args.timeout)
        except subprocess.TimeoutExpired:
            emit({"ok": False, "error": f"ngspice timed out after {args.timeout:g} s"}, 1)
        if proc.returncode != 0 or not wave.exists():
            emit({"ok": False, "error": "ngspice did not write the node", "log_tail": proc.stdout[-500:]}, 1)

        data = read_wave(wave)
        if not data:
            emit({"ok": False, "error": "the transient wrote no samples"}, 1)

        band = args.tol * abs(args.final)
        last_bad = -1
        for i, (_, v) in enumerate(data):
            if abs(v - args.final) > band:
                last_bad = i
        t0 = data[0][0]
        if last_bad == len(data) - 1:
            emit({"ok": False, "settling_s": None, "settled": False, "band": band,
                  "error": "the node did not settle inside the band before the end of the run"}, 1)
        t_settle = data[last_bad + 1][0] - t0 if last_bad >= 0 else 0.0
        emit({"ok": True, "settling_s": t_settle, "settled": True, "band": band,
              "final": args.final, "samples": len(data)})


if __name__ == "__main__":
    main()
