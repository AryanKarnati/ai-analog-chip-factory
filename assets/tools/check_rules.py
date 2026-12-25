#!/usr/bin/env python3
"""Run a KLayout design-rule deck in batch mode and count the violations in its report.

Usage:
  check_rules.py --gds FILE --deck FILE [--top CELL] [--report FILE] [--set NAME=VALUE]... [--timeout S]

The deck gets the variables input (the GDS), report (the .lyrdb output), and top and topcell (when --top is given), and
every --set. --deck may also be the kit's own runner, a Python program such as the IHP kit's
libs.tech/klayout/tech/drc/run_drc.py: it runs all of the kit's rule tables, and --set precheck_drc, --set no_density and
the like become its options. That is the check to use for a kit that has one: the deck alone leaves tables out.
A plain-text deck whose name ends in .lydrc is copied to a .drc file first, because KLayout
only runs plain text as a script when its name ends in .drc.
Prints {"ok", "violations", "by_rule", "report"}. The report defaults to <gds>.<deck>.lyrdb.
"""
import argparse
import json
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def count_report(path: Path) -> tuple[int, dict]:
    """Count the items of a .lyrdb report per category name."""
    root = ET.parse(path).getroot()
    names = {}
    for cat in root.iter("category"):
        name = (cat.findtext("name") or "").strip()
        names[name] = name
    by_rule: Counter = Counter()
    total = 0
    for item in root.iter("item"):
        total += 1
        raw = (item.findtext("category") or "").strip().strip("'\"")
        by_rule[names.get(raw, raw) or "(no category)"] += 1
    return total, dict(by_rule)


def main() -> None:
    ap = argparse.ArgumentParser(description="Run a KLayout DRC deck on a GDS file and count violations.")
    ap.add_argument("--gds", required=True, help="layout to check")
    ap.add_argument("--deck", required=True, help="KLayout DRC deck (.lydrc, .drc or .rb)")
    ap.add_argument("--top", default=None, help="top cell name, if the deck needs one")
    ap.add_argument("--report", default=None, help="where to keep the .lyrdb report")
    ap.add_argument("--set", action="append", default=[], metavar="NAME[=VALUE]", help="a variable of the deck, or an option of the runner")
    ap.add_argument("--timeout", type=float, default=900.0)
    args = ap.parse_args()

    if shutil.which("klayout") is None:
        emit({"ok": False, "error": "klayout not found"}, 2)
    gds = Path(args.gds).resolve()
    deck = Path(args.deck).resolve()
    if not gds.is_file():
        emit({"ok": False, "error": f"layout not found: {args.gds}"}, 1)
    if not deck.is_file():
        emit({"ok": False, "error": f"deck not found: {args.deck}"}, 1)
    report = Path(args.report).resolve() if args.report else gds.with_name(f"{gds.stem}.{deck.stem}.lyrdb")
    report.parent.mkdir(parents=True, exist_ok=True)
    if report.exists():
        report.unlink()

    with tempfile.TemporaryDirectory(prefix="check-rules-") as tmp:
        run_deck = deck
        if deck.suffix == ".lydrc" and not deck.read_text(errors="replace").lstrip().startswith("<"):
            run_deck = Path(tmp) / f"{deck.stem}.drc"
            shutil.copyfile(deck, run_deck)
        runner = deck.suffix == ".py"
        if runner:
            cmd = [sys.executable, str(deck), f"--path={gds}", f"--run_dir={tmp}/run", "--mp=1"]
            cmd += [f"--topcell={args.top}"] if args.top else []
            cmd += [f"--{item}" for item in args.set]
        else:
            cmd = ["klayout", "-b", "-r", str(run_deck), "-rd", f"input={gds}", "-rd", f"report={report}"]
            if args.top:
                cmd += ["-rd", f"top={args.top}", "-rd", f"topcell={args.top}"]
            for item in args.set:
                cmd += ["-rd", item if "=" in item else f"{item}=true"]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout, cwd=tmp)
        except subprocess.TimeoutExpired:
            emit({"ok": False, "error": f"klayout timed out after {args.timeout:g} s"}, 1)
        if runner:            # it ends with 1 when there are violations: its report counts, not its exit code
            found = sorted(Path(tmp, "run").glob("*.lyrdb"))
            whole = [f for f in found if f.stem.endswith("_full")] or found
            if len(whole) == 1:
                shutil.copyfile(whole[0], report)
                proc.returncode = 0

    if proc.returncode != 0 or not report.exists():
        tail = (proc.stdout + proc.stderr).strip().splitlines()[-5:]
        emit({"ok": False, "error": "the deck did not write a report", "log_tail": tail}, 1)
    try:
        total, by_rule = count_report(report)
    except ET.ParseError as e:
        emit({"ok": False, "error": f"report is not valid XML: {e}", "report": str(report)}, 1)
    emit({"ok": True, "violations": total, "by_rule": by_rule, "report": str(report)})


if __name__ == "__main__":
    main()
