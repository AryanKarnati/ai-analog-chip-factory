#!/usr/bin/env python3
"""Precheck one GDSII file before it goes to a foundry.

Usage:
  precheck_gds.py --gds FILE [--manifest manifest.json] [--deck FILE] [--timeout S]

Checks, each reported in "checks": the file exists; it is a valid GDSII stream (HEADER first,
ENDLIB last, records well formed); its checksum matches the manifest when it is listed there;
it has at least one top cell (KLayout, skipped when KLayout is missing); and, when --deck is
given, the DRC deck finds zero violations (through check_rules.py).
Prints {"ok", "checks": [{"check", "ok", "detail"}]}. A skipped check has ok null and does not fail.
"""
import argparse
import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
GDS_HEADER_RECORD = 0x00   # HEADER
GDS_ENDLIB_RECORD = 0x04   # ENDLIB

TOPCELL_SCRIPT = r'''
import json
import pya
lay = pya.Layout()
lay.read(precheck_in)
tops = [c.name for c in lay.top_cells()]
with open(precheck_out, "w") as f:
    json.dump({"tops": tops}, f)
'''


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def check_stream(path: Path) -> tuple[bool, str]:
    """Walk the GDSII records: each is a 2-byte big-endian length, a record type and a data type.

    Records end at ENDLIB. Bytes after ENDLIB must all be zero: real files are often padded with zeros to a block size.
    """
    data = path.read_bytes()
    if len(data) < 4:
        return False, "file is too short to be GDSII"
    pos, first, count = 0, None, 0
    endlib_end = None
    while pos < len(data) and endlib_end is None:
        if pos + 4 > len(data):
            return False, f"{len(data) - pos} bytes at the end are not a whole record"
        length = int.from_bytes(data[pos:pos + 2], "big")
        if length < 4 or pos + length > len(data):
            return False, f"bad record length {length} at byte {pos}"
        rtype = data[pos + 2]
        if first is None:
            first = rtype
        count += 1
        pos += length
        if rtype == GDS_ENDLIB_RECORD:
            endlib_end = pos
    if first != GDS_HEADER_RECORD:
        return False, "the first record is not HEADER"
    if endlib_end is None:
        return False, "the last record is not ENDLIB"
    tail = data[endlib_end:]
    nonzero = sum(1 for b in tail if b)
    if nonzero:
        return False, f"{nonzero} non-zero bytes after ENDLIB"
    detail = f"valid GDSII stream, {count} records"
    if tail:
        detail += f", {len(tail)} zero padding bytes after ENDLIB"
    return True, detail


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def manifest_entry(gds: Path, manifest: Path) -> str | None:
    root = manifest.parent
    keys = []
    try:
        keys.append(gds.relative_to(root).as_posix())
    except ValueError:
        pass
    keys.append(gds.name)
    listed = json.loads(manifest.read_text())
    for k in keys:
        if k in listed:
            return listed[k]
    return None


def top_cells(gds: Path, timeout: float) -> tuple[bool | None, str]:
    if shutil.which("klayout") is None:
        return None, "klayout not found, skipped"
    with tempfile.TemporaryDirectory(prefix="precheck-") as tmp:
        script = Path(tmp) / "tops.py"
        out = Path(tmp) / "tops.json"
        script.write_text(TOPCELL_SCRIPT)
        cmd = ["klayout", "-b", "-r", str(script), "-rd", f"precheck_in={gds}", "-rd", f"precheck_out={out}"]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, cwd=tmp)
        except subprocess.TimeoutExpired:
            return False, "klayout timed out reading the file"
        if proc.returncode != 0 or not out.exists():
            return False, "klayout could not read the file"
        tops = json.loads(out.read_text())["tops"]
    if not tops:
        return False, "no top cell"
    return True, f"{len(tops)} top cell(s): {', '.join(tops[:5])}"


def main() -> None:
    ap = argparse.ArgumentParser(description="Precheck a GDSII file before it goes to a foundry.")
    ap.add_argument("--gds", required=True)
    ap.add_argument("--manifest", default=None, help="manifest.json of {path: sha256}")
    ap.add_argument("--deck", default=None, help="DRC deck to run through check_rules.py")
    ap.add_argument("--timeout", type=float, default=900.0)
    args = ap.parse_args()

    gds = Path(args.gds).resolve()
    checks = []

    def add(name, ok, detail):
        checks.append({"check": name, "ok": ok, "detail": detail})

    if not gds.is_file():
        add("file exists", False, f"no file at {args.gds}")
        emit({"ok": False, "checks": checks}, 1)
    add("file exists", True, str(gds))

    ok, detail = check_stream(gds)
    add("GDSII header and records", ok, detail)

    if args.manifest:
        manifest = Path(args.manifest).resolve()
        if not manifest.is_file():
            add("manifest checksum", False, f"no manifest at {args.manifest}")
        else:
            expected = manifest_entry(gds, manifest)
            if expected is None:
                add("manifest checksum", False, "this file is not listed in the manifest")
            else:
                actual = sha256(gds)
                add("manifest checksum", actual == expected,
                    "checksum matches" if actual == expected else f"expected {expected}, got {actual}")
    else:
        add("manifest checksum", None, "no manifest given, skipped")

    if ok:
        tops_ok, tops_detail = top_cells(gds, args.timeout)
        add("top cell", tops_ok, tops_detail)
    else:
        add("top cell", None, "skipped because the file is not a valid GDSII stream")

    if args.deck:
        deck = Path(args.deck).resolve()
        cmd = [sys.executable, str(HERE / "check_rules.py"), "--gds", str(gds), "--deck", str(deck)]
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=args.timeout + 60)
        try:
            result = json.loads(proc.stdout)
        except json.JSONDecodeError:
            result = {"ok": False, "error": "check_rules.py gave no JSON"}
        if result.get("ok"):
            n = result["violations"]
            add("DRC deck", n == 0, f"{n} violation(s)" + (f": {result['by_rule']}" if n else "")
                + f" (report {result['report']})")
        else:
            add("DRC deck", False, result.get("error", "the deck did not run"))
    else:
        add("DRC deck", None, "no deck given, skipped")

    all_ok = all(c["ok"] is not False for c in checks)
    emit({"ok": all_ok, "checks": checks}, 0 if all_ok else 1)


if __name__ == "__main__":
    main()
