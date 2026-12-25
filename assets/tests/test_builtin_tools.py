"""Tests for the built-in tool scripts (assets/tools/*.py). They test Python programs, so they stay Python.
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
BUILTIN = ROOT / "tools"
PY = sys.executable

HAS_NGSPICE = shutil.which("ngspice") is not None
HAS_KLAYOUT = shutil.which("klayout") is not None
IHP = Path.home() / "pdk" / "IHP-Open-PDK" / "ihp-sg13g2" / "libs.tech"
MAGIC = shutil.which("magic") or shutil.which(str(Path.home() / "pdk" / "tools" / "magic" / "bin" / "magic"))
LVS = IHP / "klayout" / "tech" / "lvs"
# the kit's runners need the klayout package: the factory's lab has it (also from a work copy under .wt/)
LAB = next((p for up in (ROOT.parent, ROOT.parent.parent.parent) if (p := up / ".lab" / "bin" / "python").exists()), None)
needs_ihp = pytest.mark.skipif(not (HAS_KLAYOUT and LVS.is_dir() and LAB), reason="klayout, the IHP kit or the lab is missing")
needs_ngspice = pytest.mark.skipif(not HAS_NGSPICE, reason="ngspice is not installed")
needs_klayout = pytest.mark.skipif(not HAS_KLAYOUT, reason="klayout is not installed")


def run_tool(script: str, *args: str, timeout: int = 900) -> tuple[int, dict]:
    proc = subprocess.run([PY, str(BUILTIN / script), *args], capture_output=True, text=True, timeout=timeout)
    return proc.returncode, json.loads(proc.stdout)


def write_gds(path: Path, boxes: list[tuple[int, int, int, int]], layer=(1, 0)) -> Path:
    """Write a GDSII file with one top cell holding boxes on one layer (coordinates in dbu, 1 nm)."""
    script = path.with_suffix(".make.py")
    script.write_text(
        "import pya\n"
        "lay = pya.Layout()\n"
        "top = lay.create_cell('TOP')\n"
        f"li = lay.insert_layer(pya.LayerInfo({layer[0]}, {layer[1]}))\n"
        f"for b in {boxes!r}:\n"
        "    top.shapes(li).insert(pya.Box(*b))\n"
        f"lay.write({str(path)!r})\n"
    )
    proc = subprocess.run(["klayout", "-b", "-r", str(script)], capture_output=True, text=True, timeout=300)
    assert proc.returncode == 0 and path.exists(), proc.stderr
    return path


# ───────────────────────── built-in tools: help and missing programs ─────────────────────────

@pytest.mark.parametrize("script", sorted(p.name for p in BUILTIN.glob("*.py")))
def test_builtin_help(script):
    proc = subprocess.run([PY, str(BUILTIN / script), "--help"], capture_output=True, text=True)
    assert proc.returncode == 0
    assert "usage" in proc.stdout.lower()


def test_missing_program_reports_json(tmp_path):
    env = {"PATH": str(tmp_path)}  # no programs at all
    proc = subprocess.run([PY, str(BUILTIN / "run_corners.py"), "--netlist", str(tmp_path / "x.cir")],
                          capture_output=True, text=True, env=env)
    assert proc.returncode == 2
    assert json.loads(proc.stdout) == {"ok": False, "error": "ngspice not found"}


# ───────────────────────── ngspice tools ─────────────────────────

RC_MEAS = """* RC step with a temperature-dependent resistor
V1 in 0 PULSE(0 1 0 1n 1n 1m 2m)
R1 in out 1k tc1=0.01
C1 out 0 1u
.tran 10u 5m
.meas tran vmax MAX v(out)
.end
"""

RC_STEP = """* RC step
V1 in 0 PULSE(0 1 0 1n 1n 1 2)
R1 in out 1k
C1 out 0 1u
.tran 10u 10m
.end
"""


@needs_ngspice
def test_run_corners_two_temperatures(tmp_path):
    net = tmp_path / "rc.cir"
    net.write_text(RC_MEAS)
    code, out = run_tool("run_corners.py", "--netlist", str(net), "--temp", "27", "--temp", "85")
    assert code == 0 and out["ok"] is True
    assert [r["temp"] for r in out["runs"]] == [27.0, 85.0]
    for r in out["runs"]:
        assert r["ok"] is True
        assert "vmax" in r["meas"]
    hot, cold = out["runs"][1]["meas"]["vmax"], out["runs"][0]["meas"]["vmax"]
    # the resistor rises with temperature, so the node charges less within the pulse
    assert hot < cold


@needs_ngspice
def test_check_settling_rc_step(tmp_path):
    net = tmp_path / "step.cir"
    net.write_text(RC_STEP)
    code, out = run_tool("check_settling.py", "--netlist", str(net), "--node", "out",
                         "--final", "1", "--tol", "0.01")
    assert code == 0 and out["ok"] is True
    # tau = 1 ms, and 1 percent takes about 4.6 tau
    assert 4.3e-3 < out["settling_s"] < 4.9e-3


@needs_ngspice
def test_check_settling_reports_no_settling(tmp_path):
    net = tmp_path / "step.cir"
    net.write_text(RC_STEP)
    code, out = run_tool("check_settling.py", "--netlist", str(net), "--node", "out",
                         "--final", "1", "--tol", "0.01", "--tstop", "2m")
    assert code == 1 and out["ok"] is False and out["settling_s"] is None


# ───────────────────────── KLayout tools ─────────────────────────

DRC_DECK = """source($input)
report("t", $report)
input(1,0).width(0.5).output("w","too narrow")
"""


@needs_klayout
def test_check_rules_counts_one_narrow_box(tmp_path):
    gds = write_gds(tmp_path / "drc.gds", [(0, 0, 300, 10000), (2000, 0, 4000, 10000)])  # 0.3 um and 2 um wide
    deck = tmp_path / "narrow.drc"
    deck.write_text(DRC_DECK)
    code, out = run_tool("check_rules.py", "--gds", str(gds), "--deck", str(deck))
    assert code == 0 and out["ok"] is True
    assert out["violations"] == 1
    assert out["by_rule"] == {"w": 1}
    assert Path(out["report"]).exists()


@needs_klayout
def test_xor_layout_differs_and_identical(tmp_path):
    a = write_gds(tmp_path / "a.gds", [(0, 0, 500, 10000), (2000, 0, 4000, 10000)])
    b = write_gds(tmp_path / "b.gds", [(0, 0, 500, 10000), (2000, 0, 4000, 10000), (5000, 0, 5100, 100)])
    code, out = run_tool("xor_layout.py", "--a", str(a), "--b", str(b))
    assert code == 1 and out["ok"] is False
    assert out["differences"] > 0
    assert out["by_layer"] == {"1/0": out["differences"]}

    same = write_gds(tmp_path / "same.gds", [(0, 0, 500, 10000), (2000, 0, 4000, 10000)])
    code, out = run_tool("xor_layout.py", "--a", str(a), "--b", str(same))
    assert code == 0 and out["differences"] == 0 and out["ok"] is True


@needs_klayout
def test_extract_wiring_runs_a_deck(tmp_path):
    gds = write_gds(tmp_path / "x.gds", [(0, 0, 500, 10000)])
    deck = tmp_path / "extract.drc"
    deck.write_text('File.write($outdir + "/netlist.txt", "extracted from " + $input)\n')
    outdir = tmp_path / "out"
    code, out = run_tool("extract_wiring.py", "--gds", str(gds), "--deck", str(deck), "--outdir", str(outdir))
    assert code == 0 and out["ok"] is True
    names = [Path(o["path"]).name for o in out["outputs"]]
    assert "netlist.txt" in names


@needs_klayout
def test_precheck_gds_valid_and_invalid(tmp_path):
    gds = write_gds(tmp_path / "ok.gds", [(0, 0, 500, 10000)])
    code, out = run_tool("precheck_gds.py", "--gds", str(gds))
    assert code == 0 and out["ok"] is True
    names = {c["check"]: c["ok"] for c in out["checks"]}
    assert names["GDSII header and records"] is True
    assert names["top cell"] is True

    bad = tmp_path / "bad.gds"
    bad.write_bytes(b"not a layout at all")
    code, out = run_tool("precheck_gds.py", "--gds", str(bad))
    assert code == 1 and out["ok"] is False


@needs_klayout
def test_precheck_gds_accepts_zero_padding_after_endlib(tmp_path):
    gds = write_gds(tmp_path / "padded.gds", [(0, 0, 500, 10000)])
    gds.write_bytes(gds.read_bytes() + bytes(2048))
    code, out = run_tool("precheck_gds.py", "--gds", str(gds))
    checks = {c["check"]: c for c in out["checks"]}
    assert checks["GDSII header and records"]["ok"] is True
    assert "2048 zero padding bytes" in checks["GDSII header and records"]["detail"]
    assert code == 0 and out["ok"] is True

    junk = tmp_path / "junk.gds"
    junk.write_bytes(gds.read_bytes()[:-2048] + bytes(2040) + b"\x01" * 8)
    code, out = run_tool("precheck_gds.py", "--gds", str(junk))
    assert {c["check"]: c["ok"] for c in out["checks"]}["GDSII header and records"] is False


# ───────────────────────── checksums and comparisons ─────────────────────────

def test_compare_checksum(tmp_path):
    import hashlib
    f = tmp_path / "files" / "a.txt"
    f.parent.mkdir()
    f.write_text("hello")
    good = hashlib.sha256(b"hello").hexdigest()
    manifest = tmp_path / "manifest.json"
    manifest.write_text(json.dumps({"files/a.txt": good}))
    code, out = run_tool("compare_checksum.py", "--manifest", str(manifest))
    assert code == 0 and out["ok"] is True and out["mismatches"] == []

    f.write_text("changed")
    manifest.write_text(json.dumps({"files/a.txt": good, "files/gone.txt": good}))
    code, out = run_tool("compare_checksum.py", "--manifest", str(manifest))
    assert code == 1 and out["ok"] is False
    reasons = {m["path"]: m["reason"] for m in out["mismatches"]}
    assert reasons == {"files/a.txt": "checksum differs", "files/gone.txt": "missing"}


def test_compare_to_reference(tmp_path):
    a = tmp_path / "a.json"
    b = tmp_path / "b.json"
    a.write_text(json.dumps({"items": [{"value": 1.0}, {"value": [2.0, 3.0]}]}))
    b.write_text(json.dumps({"items": [{"value": 1.0}, {"value": [2.0, 3.0]}]}))
    code, out = run_tool("compare_to_reference.py", "--a", str(a), "--b", str(b))
    assert code == 0 and out["ok"] is True and out["max_abs_error"] == 0

    c = tmp_path / "c.json"
    c.write_text(json.dumps({"items": [{"value": 1.0001}, {"value": [2.0, 3.0]}]}))
    code, out = run_tool("compare_to_reference.py", "--a", str(c), "--b", str(b))
    assert code == 1 and out["ok"] is False
    assert "items[0].value" in out["first_mismatch"]

    code, out = run_tool("compare_to_reference.py", "--a", str(c), "--b", str(b), "--rtol", "1e-3")
    assert code == 0 and out["ok"] is True
    assert out["max_abs_error"] == pytest.approx(1e-4)
    assert out["max_rel_error"] == pytest.approx(1e-4)

    d = tmp_path / "d.json"
    d.write_text(json.dumps({"items": [{"value": 1.0}]}))
    code, out = run_tool("compare_to_reference.py", "--a", str(d), "--b", str(b))
    assert code == 1 and out["ok"] is False


def test_seal_tests_reproducible(tmp_path):
    items = tmp_path / "items.json"
    items.write_text(json.dumps([{"prompt": f"p{i}"} for i in range(10)]))
    out1, out2 = tmp_path / "s1", tmp_path / "s2"
    code, r1 = run_tool("seal_tests.py", "--items", str(items), "--seed", "7", "--hidden-share", "0.3", "--out", str(out1))
    assert code == 0
    run_tool("seal_tests.py", "--items", str(items), "--seed", "7", "--hidden-share", "0.3", "--out", str(out2))
    assert r1["open"] == 7 and r1["hidden"] == 3
    assert (out1 / "open.json").read_bytes() == (out2 / "open.json").read_bytes()
    assert (out1 / "hidden.json").read_bytes() == (out2 / "hidden.json").read_bytes()
    opened = json.loads((out1 / "open.json").read_text())
    hidden = json.loads((out1 / "hidden.json").read_text())
    assert sorted(x["prompt"] for x in opened + hidden) == sorted(f"p{i}" for i in range(10))


def test_read_pdk_ihp(tmp_path):
    ihp = Path.home() / "pdk" / "IHP-Open-PDK" / "ihp-sg13g2"
    if not ihp.is_dir():
        pytest.skip("the IHP SG13G2 process kit is not installed")
    code, out = run_tool("read_pdk.py", "--pdk", str(ihp))
    assert code == 0 and out["ok"] is True
    cats = out["categories"]
    assert set(cats) == {"models", "drc_lvs_decks", "layer_maps", "gds_dirs", "lef_dirs", "pad_io_dirs"}
    assert cats["models"]["count"] > 0


def test_score_hidden_set(tmp_path):
    ref = {"items": [
        {"id": "a", "top_token": "x", "logprobs": {"x": -0.1, "y": -2.3}},
        {"id": "b", "top_token": "y", "logprobs": {"x": -1.0, "y": -0.5}},
    ]}
    ref_path = tmp_path / "ref.json"
    ref_path.write_text(json.dumps(ref))
    code, out = run_tool("score_hidden_set.py", "--reference", str(ref_path), "--candidate", str(ref_path))
    assert code == 0 and out["ok"] is True
    assert out["agreement"] == 1.0 and out["flips"] == 0 and out["n"] == 2
    assert out["divergence"] == pytest.approx(0.0, abs=1e-12)

    cand = {"items": [
        {"id": "a", "top_token": "y", "logprobs": {"x": -2.0, "y": -0.2}},
        {"id": "b", "top_token": "y", "logprobs": {"x": -1.0, "y": -0.5}},
    ]}
    cand_path = tmp_path / "cand.json"
    cand_path.write_text(json.dumps(cand))
    code, out = run_tool("score_hidden_set.py", "--reference", str(ref_path), "--candidate", str(cand_path))
    assert out["agreement"] == 0.5 and out["flips"] == 1
    assert out["divergence"] > 0

    no_lp = {"items": [{"id": "a", "top_token": "x"}]}
    p = tmp_path / "nolp.json"
    p.write_text(json.dumps(no_lp))
    code, out = run_tool("score_hidden_set.py", "--reference", str(p), "--candidate", str(p))
    assert out["divergence"] is None


# ───────────────────────── the IHP kit's own runners and magic (PILOT-LOG.md, F9) ─────────────────────────

def lab_tool(name: str, *args: str) -> dict:
    """One tool run with the lab's Python, as agents and tests run it: its JSON answer."""
    proc = subprocess.run([str(LAB), str(BUILTIN / name), *args], capture_output=True, text=True, timeout=120)
    return json.loads(proc.stdout.strip().splitlines()[-1])


@needs_ihp
def test_the_kits_own_lvs_runner_tells_a_match_from_a_mismatch(tmp_path):
    unit = LVS / "testing" / "testcases" / "unit" / "mos_devices"
    gds, cdl = unit / "layout" / "sg13_lv_nmos.gds", unit / "netlist" / "sg13_lv_nmos.cdl"
    wrong = tmp_path / "wrong.cdl"
    text = cdl.read_text()
    assert "w=9.53u" in text.lower()
    wrong.write_text(re.sub("w=9.53u", "w=9.13u", text, flags=re.I))
    for netlist, want in ((cdl, True), (wrong, False)):
        out = lab_tool("extract_wiring.py", "--gds", str(gds), "--deck", str(LVS / "run_lvs.py"), "--netlist", str(netlist),
                             "--top", "sg13_lv_nmos", "--outdir", str(tmp_path / str(want)), "--set", "ignore_top_ports_mismatch")
        assert out["match"] is want, out


@needs_ihp
@pytest.mark.skipif(not MAGIC, reason="magic is not installed")
def test_magic_gives_the_capacitances_and_the_kits_drc_runner_counts(tmp_path, monkeypatch):
    monkeypatch.setenv("PATH", f"{Path(MAGIC).parent}:{os.environ['PATH']}")
    rc = IHP / "magic" / "ihp-sg13g2.magicrc"
    draw = tmp_path / "draw.tcl"
    draw.write_text("load probe\nsg13g2::sg13_lv_nmos_draw [dict replace [sg13g2::sg13_lv_nmos_defaults] w 1.0 l 0.13]\n"
                    "gds write probe.gds\nquit -noprompt\n")
    subprocess.run([MAGIC, "-dnull", "-noconsole", "-rcfile", str(rc), str(draw)], cwd=tmp_path, stdin=subprocess.DEVNULL,
                   capture_output=True, timeout=60, check=True)
    gds = tmp_path / "probe.gds"
    out = lab_tool("extract_wiring.py", "--gds", str(gds), "--deck", str(rc), "--top", "probe", "--outdir", str(tmp_path / "x"))
    netlist = (tmp_path / "x" / "probe.spice").read_text()
    assert out["ok"] and "sg13_lv_nmos" in netlist and "\nC0 " in netlist, out
    out = lab_tool("check_rules.py", "--gds", str(gds), "--deck", str(IHP / "klayout" / "tech" / "drc" / "run_drc.py"),
                         "--top", "probe", "--report", str(tmp_path / "r.lyrdb"), "--set", "precheck_drc", "--set", "no_density")
    # one bare transistor breaks only the smallest metal area
    assert out["ok"] and set(out["by_rule"]) <= {"M1.d", "M2.d"} and out["violations"] > 0, out
