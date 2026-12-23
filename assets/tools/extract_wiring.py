#!/usr/bin/env python3
"""Run a KLayout extraction or LVS deck in batch mode and report what it wrote.

Usage:
  extract_wiring.py --gds FILE --deck DECK [--netlist SCHEMATIC] [--outdir DIR] [--timeout S]

This is a thin runner: the deck comes from the process kit. The deck gets the variables
input (the GDS), netlist (the schematic, when given), outdir (the output folder) and
report (outdir/report.lyrdb). Prints {"ok", "outputs": [{"path", "bytes"}], "exit_code", "outdir"}.
"""
import argparse
import json
import shutil
import subprocess
import sys
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    ap = argparse.ArgumentParser(description="Run a KLayout extraction or LVS deck on a GDS file.")
    ap.add_argument("--gds", required=True, help="layout to extract")
    ap.add_argument("--deck", required=True, help="KLayout deck from the process kit")
    ap.add_argument("--netlist", default=None, help="schematic netlist to compare against, if the deck needs one")
    ap.add_argument("--outdir", default=None, help="output folder (default: <gds>.extract next to the layout)")
    ap.add_argument("--timeout", type=float, default=3600.0)
    args = ap.parse_args()

    if shutil.which("klayout") is None:
        emit({"ok": False, "error": "klayout not found"}, 2)
    gds = Path(args.gds).resolve()
    deck = Path(args.deck).resolve()
    if not gds.is_file():
        emit({"ok": False, "error": f"layout not found: {args.gds}"}, 1)
    if not deck.is_file():
        emit({"ok": False, "error": f"deck not found: {args.deck}"}, 1)
    outdir = Path(args.outdir).resolve() if args.outdir else gds.with_name(f"{gds.stem}.extract")
    outdir.mkdir(parents=True, exist_ok=True)

    cmd = ["klayout", "-b", "-r", str(deck),
           "-rd", f"input={gds}", "-rd", f"outdir={outdir}", "-rd", f"report={outdir / 'report.lyrdb'}"]
    if args.netlist:
        netlist = Path(args.netlist).resolve()
        if not netlist.is_file():
            emit({"ok": False, "error": f"netlist not found: {args.netlist}"}, 1)
        cmd += ["-rd", f"netlist={netlist}"]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout, cwd=outdir)
    except subprocess.TimeoutExpired:
        emit({"ok": False, "error": f"klayout timed out after {args.timeout:g} s"}, 1)

    outputs = [{"path": str(p), "bytes": p.stat().st_size} for p in sorted(outdir.rglob("*")) if p.is_file()]
    result = {"ok": proc.returncode == 0, "outputs": outputs, "exit_code": proc.returncode, "outdir": str(outdir)}
    if proc.returncode != 0:
        result["error"] = "the deck exited with an error"
        result["log_tail"] = (proc.stdout + proc.stderr).strip().splitlines()[-5:]
    emit(result, 0 if result["ok"] else 1)


if __name__ == "__main__":
    main()
