"""Outside adapters: the foundry that takes the signed bundle (DESIGN.md §5.3).

make_foundry(name) returns an object with `name` and submit(order_id, bundle_dir, attempt) ->
{"status": "accepted" | "rejected" | "pending", "report": str}.

- dryrun: checks the manifest; may reject once at random on attempt 1 (sim["fail"]["outside"]).
- local-precheck: checks the manifest and runs precheck_gds.py on every .gds file.
- manual: nothing is sent; a person records the foundry's answer later.
"""
from __future__ import annotations

import hashlib
import json
import random
import subprocess
import sys
from pathlib import Path

PRECHECK = Path(__file__).resolve().parent / "tools" / "builtin" / "precheck_gds.py"
MANUAL_REPORT = "The bundle is ready to upload. Record the foundry's answer when it arrives."


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def manifest_findings(bundle_dir: Path) -> list[str]:
    """Problems with manifest.json in the bundle: a missing manifest, or files whose checksum differs."""
    manifest = bundle_dir / "manifest.json"
    if not manifest.is_file():
        return ["there is no manifest.json in the bundle"]
    try:
        listed = json.loads(manifest.read_text())
    except json.JSONDecodeError as e:
        return [f"manifest.json is not valid JSON ({e})"]
    if not isinstance(listed, dict):
        return ["manifest.json must map each file to its sha256"]
    problems = []
    for rel, expected in sorted(listed.items()):
        path = bundle_dir / rel
        if not path.is_file():
            problems.append(f"{rel} is listed in the manifest but missing from the bundle")
        elif _sha256(path) != expected:
            problems.append(f"{rel} does not match its checksum in the manifest")
    return problems


def _rejected(problems: list[str]) -> dict:
    lines = "; ".join(problems)
    return {"status": "rejected", "report": f"The foundry's precheck found problems: {lines}."}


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
        problems = manifest_findings(bundle_dir)
        for gds in sorted(bundle_dir.rglob("*.gds")):
            proc = subprocess.run([sys.executable, str(PRECHECK), "--gds", str(gds)],
                                  capture_output=True, text=True, timeout=1800)
            try:
                result = json.loads(proc.stdout)
            except json.JSONDecodeError:
                problems.append(f"{gds.name}: the precheck gave no result")
                continue
            if not result.get("ok"):
                bad = [c for c in result.get("checks", []) if c.get("ok") is False]
                details = "; ".join(f"{c['check']}: {c['detail']}" for c in bad) or "failed"
                problems.append(f"{gds.name}: {details}")
        if problems:
            return _rejected(problems)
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
