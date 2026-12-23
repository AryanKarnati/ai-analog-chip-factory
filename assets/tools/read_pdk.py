#!/usr/bin/env python3
"""Summarise a process design kit folder: models, check decks, layer maps and pad libraries.

Usage:
  read_pdk.py --pdk DIR [--examples N]

Prints {"ok", "pdk", "name", "categories": {category: {"count", "examples"}}}. Categories:
models (*.lib, *.spice, *.osdi), drc_lvs_decks (*.lydrc, *.lylvs, *.drc), layer_maps (*.lyp, *.map),
gds_dirs and lef_dirs (folders holding *.gds or *.lef files), pad_io_dirs (those gds/lef folders
whose path mentions pad or io). Examples are paths relative to the PDK folder.
"""
import argparse
import json
import os
import sys
from pathlib import Path

MODEL_SUFFIXES = (".lib", ".spice", ".osdi")
DECK_SUFFIXES = (".lydrc", ".lylvs", ".drc")
LAYERMAP_SUFFIXES = (".lyp", ".map")


def emit(obj, code=0):
    print(json.dumps(obj))
    sys.exit(code)


def main() -> None:
    ap = argparse.ArgumentParser(description="Summarise a process design kit folder.")
    ap.add_argument("--pdk", required=True, help="the PDK root folder")
    ap.add_argument("--examples", type=int, default=5, help="how many example paths to list per category")
    args = ap.parse_args()

    root = Path(args.pdk).resolve()
    if not root.is_dir():
        emit({"ok": False, "error": f"PDK folder not found: {args.pdk}"}, 1)

    found: dict[str, list[str]] = {k: [] for k in
                                   ("models", "drc_lvs_decks", "layer_maps", "gds_dirs", "lef_dirs", "pad_io_dirs")}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if not d.startswith("."))
        rel_dir = Path(dirpath).relative_to(root).as_posix()
        names = sorted(filenames)
        for name in names:
            rel = f"{rel_dir}/{name}" if rel_dir != "." else name
            low = name.lower()
            if low.endswith(MODEL_SUFFIXES):
                found["models"].append(rel)
            elif low.endswith(DECK_SUFFIXES):
                found["drc_lvs_decks"].append(rel)
            elif low.endswith(LAYERMAP_SUFFIXES):
                found["layer_maps"].append(rel)
        has_gds = any(n.lower().endswith(".gds") for n in names)
        has_lef = any(n.lower().endswith(".lef") for n in names)
        if has_gds:
            found["gds_dirs"].append(rel_dir)
        if has_lef:
            found["lef_dirs"].append(rel_dir)
        low_dir = rel_dir.lower()
        if (has_gds or has_lef) and ("pad" in low_dir or any("io" in part for part in low_dir.split("/"))):
            found["pad_io_dirs"].append(rel_dir)

    categories = {k: {"count": len(v), "examples": v[: args.examples]} for k, v in found.items()}
    emit({"ok": True, "pdk": str(root), "name": root.name, "categories": categories})


if __name__ == "__main__":
    main()
