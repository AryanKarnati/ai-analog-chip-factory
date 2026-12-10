"""Tests for the outside adapters (factory/foundry.py)."""
from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
from pathlib import Path

import pytest

from factory.foundry import make_foundry

HAS_KLAYOUT = shutil.which("klayout") is not None
needs_klayout = pytest.mark.skipif(not HAS_KLAYOUT, reason="klayout is not installed")


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def make_bundle(folder: Path, files: dict[str, bytes]) -> Path:
    folder.mkdir(parents=True, exist_ok=True)
    manifest = {}
    for rel, data in files.items():
        p = folder / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(data)
        manifest[rel] = sha(data)
    (folder / "manifest.json").write_text(json.dumps(manifest, indent=2))
    return folder


def write_gds(path: Path) -> Path:
    script = path.with_suffix(".make.py")
    script.write_text(
        "import pya\n"
        "lay = pya.Layout()\n"
        "top = lay.create_cell('TOP')\n"
        "li = lay.insert_layer(pya.LayerInfo(1, 0))\n"
        "top.shapes(li).insert(pya.Box(0, 0, 500, 10000))\n"
        f"lay.write({str(path)!r})\n"
    )
    proc = subprocess.run(["klayout", "-b", "-r", str(script)], capture_output=True, text=True, timeout=300)
    assert proc.returncode == 0 and path.exists(), proc.stderr
    return path


def test_dryrun_is_deterministic(tmp_path):
    bundle = make_bundle(tmp_path / "bundle", {"chip.txt": b"chip"})
    f1 = make_foundry("dryrun", {"fail": {"outside": 0.5}}, seed=11)
    f2 = make_foundry("dryrun", {"fail": {"outside": 0.5}}, seed=11)
    orders = [f"order-{i}" for i in range(40)]
    first = [f1.submit(o, bundle, 1)["status"] for o in orders]
    second = [f2.submit(o, bundle, 1)["status"] for o in orders]
    assert first == second
    assert set(first) == {"accepted", "rejected"}  # p = 0.5 over 40 orders gives both outcomes
    rejected = next(o for o, s in zip(orders, first) if s == "rejected")
    result = f1.submit(rejected, bundle, 1)
    assert result["report"].startswith("The foundry's precheck found")


def test_dryrun_second_attempt_is_accepted(tmp_path):
    bundle = make_bundle(tmp_path / "bundle", {"chip.txt": b"chip"})
    always_reject = make_foundry("dryrun", {"fail": {"outside": 1.0}})
    assert always_reject.submit("order-1", bundle, 1)["status"] == "rejected"
    assert always_reject.submit("order-1", bundle, 2)["status"] == "accepted"


def test_dryrun_never_rejects_when_probability_is_zero(tmp_path):
    bundle = make_bundle(tmp_path / "bundle", {"chip.txt": b"chip"})
    never = make_foundry("dryrun", {"fail": {"outside": 0.0}})
    assert all(never.submit(f"order-{i}", bundle, 1)["status"] == "accepted" for i in range(20))


def test_dryrun_rejects_a_checksum_mismatch(tmp_path):
    bundle = make_bundle(tmp_path / "bundle", {"chip.txt": b"chip", "more/x.txt": b"x"})
    (bundle / "more" / "x.txt").write_bytes(b"tampered")
    result = make_foundry("dryrun", {"fail": {"outside": 0.0}}).submit("order-1", bundle, 1)
    assert result["status"] == "rejected"
    assert "more/x.txt" in result["report"]


def test_dryrun_rejects_a_missing_manifest(tmp_path):
    bundle = tmp_path / "empty"
    bundle.mkdir()
    result = make_foundry("dryrun").submit("order-1", bundle, 1)
    assert result["status"] == "rejected"
    assert "manifest.json" in result["report"]


@needs_klayout
def test_local_precheck_accepts_a_valid_gds(tmp_path):
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    gds = write_gds(bundle / "chip.gds")
    manifest = {"chip.gds": sha(gds.read_bytes())}
    (bundle / "manifest.json").write_text(json.dumps(manifest))
    result = make_foundry("local-precheck").submit("order-1", bundle, 1)
    assert result["status"] == "accepted"


@needs_klayout
def test_local_precheck_rejects_a_broken_gds(tmp_path):
    bundle = make_bundle(tmp_path / "bundle", {"chip.gds": b"this is not GDSII"})
    result = make_foundry("local-precheck").submit("order-1", bundle, 1)
    assert result["status"] == "rejected"
    assert "chip.gds" in result["report"]


def test_manual_is_pending(tmp_path):
    result = make_foundry("manual").submit("order-1", tmp_path, 1)
    assert result == {"status": "pending",
                      "report": "The bundle is ready to upload. Record the foundry's answer when it arrives."}


def test_names_and_unknown_adapter():
    assert make_foundry("dryrun").name == "dryrun"
    assert make_foundry("local-precheck").name == "local-precheck"
    assert make_foundry("manual").name == "manual"
    with pytest.raises(ValueError):
        make_foundry("nope")
