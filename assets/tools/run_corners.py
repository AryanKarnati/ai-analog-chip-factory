#!/usr/bin/env python3
"""Run a SPICE netlist with ngspice at every corner and temperature, and collect the .meas results.

Usage:
  run_corners.py --netlist FILE [--corner NAME=LIBLINE ...] [--temp T ...] [--timeout S]

A corner's LIBLINE is the card added to the netlist, e.g. tt=".lib models.lib tt".
Each run gets a copy of the netlist with the lib card and a `.temp T` card added before `.end`.
Prints one JSON object: {"ok", "runs": [{"corner", "temp", "meas": {...}, "ok"}]}.
"""
import argparse
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

# A .meas result line starts with its name: "vmax  =  7.29e-01 at= 5.0e-03".
MEAS_RE = re.compile(r"^\s*([A-Za-z_][\w.:()\[\]-]*)\s*=\s*([-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?)")
ERROR_RE = re.compile(r"^\s*(error|fatal)\b", re.IGNORECASE | re.MULTILINE)


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def with_cards(text: str, cards: list[str]) -> str:
    """Insert cards before the last .end card (or at the end when there is none)."""
    lines = text.splitlines()
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].strip().lower() == ".end":
            return "\n".join(lines[:i] + cards + lines[i:]) + "\n"
    return "\n".join(lines + cards + [".end"]) + "\n"


def parse_meas(output: str) -> dict:
    meas = {}
    for line in output.splitlines():
        if "bytes" in line:  # ngspice's memory report, e.g. "Stack = 0 bytes."
            continue
        m = MEAS_RE.match(line)
        if m:
            meas[m.group(1)] = float(m.group(2))
    return meas


def main() -> None:
    ap = argparse.ArgumentParser(description="Run an ngspice netlist over corners and temperatures.")
    ap.add_argument("--netlist", required=True, help="SPICE netlist with .meas cards")
    ap.add_argument("--corner", action="append", default=[], metavar="NAME=LIBLINE",
                    help='corner name and the card to add, e.g. tt=".lib models.lib tt" (repeatable)')
    ap.add_argument("--temp", action="append", type=float, default=[], help="temperature in C (repeatable; default 27)")
    ap.add_argument("--timeout", type=float, default=600.0, help="seconds per ngspice run")
    args = ap.parse_args()

    if shutil.which("ngspice") is None:
        emit({"ok": False, "error": "ngspice not found"}, 2)
    net = Path(args.netlist).resolve()
    if not net.is_file():
        emit({"ok": False, "error": f"netlist not found: {args.netlist}"}, 1)

    corners = []
    for spec in args.corner:
        if "=" not in spec:
            emit({"ok": False, "error": f"corner must be NAME=LIBLINE, got: {spec}"}, 1)
        name, line = spec.split("=", 1)
        corners.append((name.strip(), line.strip()))
    if not corners:
        corners = [("nominal", "")]
    temps = args.temp or [27.0]

    base = net.read_text()
    runs = []
    with tempfile.TemporaryDirectory(prefix="run-corners-") as tmp:
        for name, lib in corners:
            for temp in temps:
                tag = re.sub(r"\W", "_", f"{name}_{temp:g}")
                cir = Path(tmp) / f"{tag}.cir"
                cards = ([lib] if lib else []) + [f".temp {temp:g}"]
                cir.write_text(with_cards(base, cards))
                run = {"corner": name, "temp": temp, "meas": {}, "ok": False}
                try:
                    # cwd = the netlist's folder, so relative .include paths still resolve
                    proc = subprocess.run(["ngspice", "-b", str(cir)], cwd=net.parent,
                                          capture_output=True, text=True, timeout=args.timeout)
                    out = proc.stdout + proc.stderr
                    run["meas"] = parse_meas(out)
                    if proc.returncode != 0:
                        run["error"] = f"ngspice exited with {proc.returncode}"
                    elif ERROR_RE.search(out):
                        run["error"] = next(l.strip() for l in out.splitlines() if ERROR_RE.match(l))
                    elif not run["meas"]:
                        run["error"] = "no .meas results found in the output"
                    else:
                        run["ok"] = True
                except subprocess.TimeoutExpired:
                    run["error"] = f"ngspice timed out after {args.timeout:g} s"
                runs.append(run)

    ok = all(r["ok"] for r in runs)
    emit({"ok": ok, "runs": runs}, 0 if ok else 1)


if __name__ == "__main__":
    main()
