#!/usr/bin/env python3
"""Pull the wiring out of a layout: compare it with the schematic (LVS), or write its netlist with parasitics.

Usage:
  extract_wiring.py --gds FILE --deck DECK [--top CELL] [--netlist SCHEMATIC] [--outdir DIR] [--set NAME[=VALUE]]...
                    [--resistance] [--flat] [--timeout S]

This is a thin runner: the deck comes from the process kit. DECK is one of three:
- a KLayout deck (.lvs, .lylvs). It gets the variables input (the GDS), topcell, netlist and schematic (the schematic, when
  given), outdir, target_netlist (outdir/extracted.cir) and report, and every --set;
- the kit's own runner, a Python program such as the IHP kit's libs.tech/klayout/tech/lvs/run_lvs.py;
- a magic start file (.magicrc), such as the IHP kit's libs.tech/magic/ihp-sg13g2.magicrc: magic writes outdir/<top>.spice,
  the netlist with every wire's capacitance (and with --resistance its resistance), for the bench after layout. --flat takes
  the hierarchy out first, so that wires of different cells see each other. Needs --top.
Prints {"ok", "outputs": [{"path", "bytes"}], "exit_code", "outdir"}, and "match" (true or false) after a comparison.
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


def magic_script(gds: Path, top: str, outdir: Path, resistance: bool, flat: bool) -> str:
    """What magic does: read the layout, extract it, and write the netlist with its parasitics."""
    lines = ["crashbackups stop", "drc off", f"gds read {{{gds}}}", f"load {top}", "select top cell"]
    if flat:
        lines += [f"flatten {top}_flat", f"load {top}_flat", f"cellname delete {top}", f"cellname rename {top}_flat {top}",
                  "select top cell"]
    lines += ["port makeall", "extract all"]
    if resistance:
        lines += ["extract do resistance", "extract all", "extresist tolerance 10", "extresist all"]
    lines += ["ext2spice lvs", "ext2spice cthresh 0", "ext2spice rthresh 0"]
    lines += ["ext2spice extresist on"] if resistance else []
    return "\n".join(lines + [f"ext2spice -o {{{outdir / (top + '.spice')}}}", "quit -noprompt", ""])


def main() -> None:
    ap = argparse.ArgumentParser(description="Run a KLayout extraction or LVS deck on a GDS file.")
    ap.add_argument("--gds", required=True, help="layout to extract")
    ap.add_argument("--deck", required=True, help="deck, runner (.py) or magic start file (.magicrc) from the process kit")
    ap.add_argument("--top", default=None, help="top cell name")
    ap.add_argument("--set", action="append", default=[], metavar="NAME[=VALUE]", help="a variable of the deck, or an option of the runner")
    ap.add_argument("--resistance", action="store_true", help="with magic: wire resistance too")
    ap.add_argument("--flat", action="store_true", help="with magic: flatten the cell first")
    ap.add_argument("--netlist", default=None, help="schematic netlist to compare against, if the deck needs one")
    ap.add_argument("--outdir", default=None, help="output folder (default: <gds>.extract next to the layout)")
    ap.add_argument("--timeout", type=float, default=3600.0)
    args = ap.parse_args()

    magic = args.deck.endswith("magicrc")
    program = "magic" if magic else "klayout"
    if shutil.which(program) is None:
        emit({"ok": False, "error": f"{program} not found"}, 2)
    if magic and not args.top:
        emit({"ok": False, "error": "magic needs --top"}, 1)
    gds = Path(args.gds).resolve()
    deck = Path(args.deck).resolve()
    if not gds.is_file():
        emit({"ok": False, "error": f"layout not found: {args.gds}"}, 1)
    if not deck.is_file():
        emit({"ok": False, "error": f"deck not found: {args.deck}"}, 1)
    outdir = Path(args.outdir).resolve() if args.outdir else gds.with_name(f"{gds.stem}.extract")
    outdir.mkdir(parents=True, exist_ok=True)

    netlist = Path(args.netlist).resolve() if args.netlist else None
    if netlist and not netlist.is_file():
        emit({"ok": False, "error": f"netlist not found: {args.netlist}"}, 1)
    if magic:
        script = outdir / "extract.tcl"
        script.write_text(magic_script(gds, args.top, outdir, args.resistance, args.flat))
        cmd = ["magic", "-dnull", "-noconsole", "-rcfile", str(deck), str(script)]
    elif deck.suffix == ".py":
        cmd = [sys.executable, str(deck), f"--layout={gds}", f"--run_dir={outdir}"]
        cmd += [f"--topcell={args.top}"] if args.top else []
        cmd += [f"--netlist={netlist}"] if netlist else ["--net_only"]
        cmd += [f"--{item}" for item in args.set]
    else:
        given = {"input": gds, "outdir": outdir, "report": outdir / "report.lyrdb", "target_netlist": outdir / "extracted.cir"}
        given |= {"topcell": args.top} if args.top else {}
        given |= {"netlist": netlist, "schematic": netlist} if netlist else {}
        cmd = ["klayout", "-b", "-r", str(deck)]
        for item in [f"{k}={v}" for k, v in given.items()] + [i if "=" in i else f"{i}=true" for i in args.set]:
            cmd += ["-rd", item]
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout, cwd=outdir, stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        emit({"ok": False, "error": f"{program} timed out after {args.timeout:g} s"}, 1)

    outputs = [{"path": str(p), "bytes": p.stat().st_size} for p in sorted(outdir.rglob("*")) if p.is_file()]
    said = proc.stdout + proc.stderr
    result = {"ok": proc.returncode == 0, "outputs": outputs, "exit_code": proc.returncode, "outdir": str(outdir)}
    if "Netlists match" in said or "Netlists don't match" in said:
        result["match"] = "Netlists don't match" not in said
    if magic and not (outdir / f"{args.top}.spice").is_file():
        result["ok"] = False
    if not result["ok"]:
        result["error"] = "magic wrote no netlist" if magic else "the deck exited with an error"
        result["log_tail"] = said.strip().splitlines()[-5:]
    emit(result, 0 if result["ok"] else 1)


if __name__ == "__main__":
    main()
