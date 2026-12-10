"""Outside adapters: the foundry that takes the signed bundle (DESIGN.md §5.3).

make_foundry(name) returns an object with `name` and submit(order_id, bundle_dir, attempt) ->
{"status": "accepted" | "rejected" | "pending", "report": str}.

- dryrun: checks the manifest; may reject once at random on attempt 1 (sim["fail"]["outside"]).
- local-precheck: checks the manifest and runs precheck_gds.py on every GDSII file (.gds, .gds2).
- manual: nothing is sent; a person records the foundry's answer later.
"""
from __future__ import annotations

import hashlib
import json
import random
import re
import subprocess
import sys
from pathlib import Path

PRECHECK = Path(__file__).resolve().parent / "tools" / "builtin" / "precheck_gds.py"
MANUAL_REPORT = "The bundle is ready to upload. Record the foundry's answer when it arrives."
NO_GDS_REPORT = "The bundle has no GDSII file."
LAYOUT_SUFFIXES = (".gds", ".gds2", ".oas")
GDS_SUFFIXES = (".gds", ".gds2")
UNLISTED_OK = {"manifest.json", "signature.json"}
PRECHECK_TIMEOUT_S = 1800


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _unsafe_key(rel: object) -> str | None:
    """A manifest key must be a relative path inside the bundle: no absolute path, no '..'."""
    if not isinstance(rel, str) or not rel:
        return f"manifest key {rel!r} is not a file name"
    if rel.startswith(("/", "\\")) or re.match(r"^[A-Za-z]:", rel):
        return f"manifest key {rel} is an absolute path"
    if ".." in re.split(r"[\\/]", rel):
        return f"manifest key {rel} contains '..'"
    return None


def manifest_findings(bundle_dir: Path) -> list[str]:
    """Problems with the bundle's manifest: a missing or bad manifest, checksums that differ, unsafe keys,
    symlinks, and files in the bundle that the manifest does not list."""
    bundle_dir = Path(bundle_dir)
    manifest = bundle_dir / "manifest.json"
    if not manifest.is_file():
        return ["there is no manifest.json in the bundle"]
    try:
        listed = json.loads(manifest.read_text())
    except (json.JSONDecodeError, UnicodeDecodeError) as e:
        return [f"manifest.json is not valid JSON ({e})"]
    if not isinstance(listed, dict):
        return ["manifest.json must map each file to its sha256"]
    problems: list[str] = []
    for rel, expected in sorted(listed.items()):
        bad = _unsafe_key(rel)
        if bad:
            problems.append(bad)
            continue
        path = bundle_dir / rel
        if path.is_symlink():
            problems.append(f"{rel} is a symlink, which is not allowed")
        elif not path.is_file():
            problems.append(f"{rel} is listed in the manifest but missing from the bundle")
        elif not isinstance(expected, str) or _sha256(path) != expected:
            problems.append(f"{rel} does not match its checksum in the manifest")
    for path in sorted(bundle_dir.rglob("*")):
        if path.is_dir() and not path.is_symlink():
            continue
        rel = path.relative_to(bundle_dir).as_posix()
        if rel in UNLISTED_OK and not path.is_symlink():
            continue
        if rel not in listed:
            problems.append(f"{rel} is in the bundle but not listed in the manifest")
    return problems


def _rejected(problems: list[str]) -> dict:
    lines = "; ".join(problems)
    return {"status": "rejected", "report": f"The foundry's precheck found problems: {lines}."}


def _precheck_one(path: Path) -> tuple[str | None, list[str]]:
    """Run precheck_gds.py on one file. Returns (problem or None, notes about skipped checks)."""
    try:
        proc = subprocess.run([sys.executable, str(PRECHECK), "--gds", str(path)],
                              capture_output=True, text=True, timeout=PRECHECK_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        return f"{path.name}: the precheck timed out", []
    except OSError as e:
        return f"{path.name}: the precheck could not run ({e.strerror or e})", []
    try:
        result = json.loads(proc.stdout)
    except ValueError:
        return f"{path.name}: the precheck gave no result", []
    if not isinstance(result, dict):
        return f"{path.name}: the precheck gave no result", []
    checks = [c for c in result.get("checks") or [] if isinstance(c, dict)]
    if not result.get("ok"):
        bad = [c for c in checks if c.get("ok") is False]
        details = "; ".join(f"{c.get('check')}: {c.get('detail')}" for c in bad) or "failed"
        return f"{path.name}: {details}", []
    notes = [f"{path.name}: {c.get('check')} ({c.get('detail')})" for c in checks if c.get("ok") is None]
    return None, notes


class DryRunFoundry:
    """Simulated foundry. Rejects some first submissions at random, reproducibly from the seed."""

    name = "dryrun"

    def __init__(self, sim: dict | None = None, seed: int = 2026):
        self.sim = sim or {}
        self.seed = seed

    def submit(self, order_id: str, bundle_dir: Path, attempt: int = 1) -> dict:
        bundle_dir = Path(bundle_dir)
        problems = manifest_findings(bundle_dir)
        if problems:
            return _rejected(problems)
        p_fail = float(((self.sim.get("fail") or {}).get("outside", 0.05)))
        if attempt == 1:
            rng = random.Random(f"{self.seed}|{order_id}|foundry")
            if rng.random() < p_fail:
                return {"status": "rejected",
                        "report": ("The foundry's precheck found a shape outside the seal ring on the top level. "
                                   "Fix it and send the files again.")}
        return {"status": "accepted", "report": "The foundry's precheck passed every file."}


class LocalPrecheckFoundry:
    """Checks the manifest and runs precheck_gds.py on every GDSII file in the bundle."""

    name = "local-precheck"

    def submit(self, order_id: str, bundle_dir: Path, attempt: int = 1) -> dict:
        bundle_dir = Path(bundle_dir)
        layout = [p for p in sorted(bundle_dir.rglob("*"))
                  if p.is_file() and p.suffix.lower() in LAYOUT_SUFFIXES]
        if not layout:
            return {"status": "rejected", "report": NO_GDS_REPORT}
        problems = manifest_findings(bundle_dir)
        skipped: list[str] = []
        for path in layout:
            if path.suffix.lower() not in GDS_SUFFIXES:
                skipped.append(f"{path.name}: OASIS files are not checked locally")
                continue
            problem, notes = _precheck_one(path)
            if problem:
                problems.append(problem)
            skipped.extend(notes)
        if problems:
            return _rejected(problems)
        if skipped:
            return {"status": "accepted",
                    "report": ("The local precheck passed, but some checks were skipped: "
                               + "; ".join(skipped) + ".")}
        return {"status": "accepted", "report": "The local precheck passed every file."}


class ManualFoundry:
    """Nothing is sent. A person uploads the bundle and records the answer."""

    name = "manual"

    def submit(self, order_id: str, bundle_dir: Path, attempt: int = 1) -> dict:
        return {"status": "pending", "report": MANUAL_REPORT}


def make_foundry(name: str, sim: dict | None = None, seed: int = 2026):
    """Build the adapter called `name`: 'dryrun', 'local-precheck' or 'manual'."""
    if name == "dryrun":
        return DryRunFoundry(sim, seed)
    if name == "local-precheck":
        return LocalPrecheckFoundry()
    if name == "manual":
        return ManualFoundry()
    raise ValueError(f"unknown foundry adapter: {name}")
