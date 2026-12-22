"""Tests for the tool registry (factory/tools/__init__.py) and the built-in tool scripts."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

import factory
from factory.tools import AGENT_TOOLS, ToolRegistry

ROOT = Path(__file__).resolve().parent.parent
BUILTIN = ROOT / "factory" / "tools" / "builtin"
DATA = ROOT / "parallel" / "src" / "data.json"
PY = sys.executable

HAS_NGSPICE = shutil.which("ngspice") is not None
HAS_KLAYOUT = shutil.which("klayout") is not None
needs_ngspice = pytest.mark.skipif(not HAS_NGSPICE, reason="ngspice is not installed")
needs_klayout = pytest.mark.skipif(not HAS_KLAYOUT, reason="klayout is not installed")

BUILTIN_TOOLS = {
    "run-corners", "check-settling", "check-rules", "xor-layout", "extract-wiring", "precheck-gds",
    "compare-checksum", "compare-to-reference", "seal-tests", "read-pdk", "score-hidden-set",
}


class _MachineStub:
    """Stands in for factory/machine.py: the real PATH lookup, looked up at call time."""

    def which(self, name):
        return shutil.which(name)

    def sandbox_available(self):
        return bool(shutil.which("bwrap") and shutil.which("socat"))

    def agent_env(self):
        return dict(os.environ)

    def secret_paths(self):
        return []


@pytest.fixture(autouse=True)
def machine(monkeypatch):
    stub = _MachineStub()
    monkeypatch.setitem(sys.modules, "factory.machine", stub)
    monkeypatch.setattr(factory, "machine", stub, raising=False)
    return stub


def load_blueprint():
    raw = json.loads(DATA.read_text())
    return SimpleNamespace(raw=raw, maker_tools=set(raw["makerTools"]))


class FakeStore:
    """Stands in for store.py: latest(order_id, page, key) -> Entry-like or None."""

    def __init__(self, entries=None):
        self.entries = entries or {}

    def latest(self, order_id, page, key):
        value = self.entries.get((order_id, page, key))
        return None if value is None else SimpleNamespace(value=value)


@pytest.fixture(scope="module")
def registry():
    return ToolRegistry(load_blueprint(), builtin_dir=BUILTIN)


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


# ───────────────────────── registry ─────────────────────────

def test_registry_counts(registry):
    names = registry.names()
    assert len(names) == 40
    assert len(set(names)) == 40
    rulers = [n for n in names if registry.is_ruler(n)]
    makers = [n for n in names if not registry.is_ruler(n)]
    assert len(makers) == 15
    assert len(rulers) == 25
    assert set(makers) == load_blueprint().maker_tools


def test_every_tool_has_a_description(registry):
    for name in registry.names():
        assert registry.description(name).strip(), name


def test_builders_come_from_tool_builders_only(registry):
    # blueprint toolBuilders (DESIGN §5.5 A): only the rulers the flow-check kit and physics-budget build have builders
    assert registry.builders("physics-budget") == ["physics-budget"]
    assert registry.builders("read-pdk") == ["flow-check"]
    assert registry.builders("check-rules") == ["flow-check"]
    assert registry.builders("trace-model") == []     # a maker tool: tasks write it, but nobody is a ruler builder
    assert registry.builders("compare-to-reference") == []
    assert registry.builders("system-model") == []


def test_no_task_may_change_a_ruler_except_its_builder(registry):
    """Only physics-budget (its own ruler) and flow-check (four kit rulers) may change a ruler (DESIGN §5.5 A)."""
    allowed = {("physics-budget", "physics-budget"), ("flow-check", "read-pdk"), ("flow-check", "check-rules"),
               ("flow-check", "extract-wiring"), ("flow-check", "precheck-gds")}
    changers = set()
    for task in load_blueprint().raw["tasks"]:
        for tool in task.get("tools") or []:
            if registry.is_ruler(tool) and registry.may_change(task, tool):
                changers.add((task["id"], tool))
    assert changers == allowed


def test_seed_entries_statuses(registry):
    entries = {e["name"]: e for e in registry.seed_entries()}
    assert len(entries) == 40
    ready = {n for n, e in entries.items() if e["status"] == "ready"}
    assert ready == BUILTIN_TOOLS | set(AGENT_TOOLS)
    for name in BUILTIN_TOOLS:
        assert entries[name]["path"] and entries[name]["sha256"]
    for name, e in entries.items():
        if name not in ready:
            assert e["status"] == "missing" and e["path"] is None and e["sha256"] is None
    assert entries["run-corners"]["ruler"] is True
    assert entries["trace-model"]["ruler"] is False
    assert entries["run-corners"]["maker_tool"] is False
    assert entries["trace-model"]["maker_tool"] is True
    assert entries["search-papers"]["agent"] is True and entries["search-papers"]["path"] is None
    assert entries["search-papers"]["description"] == "Agents search the web themselves (WebSearch, WebFetch)."


def test_agent_tool_is_listed_ready_and_never_copied(registry, tmp_path):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest, ["search-papers", "run-corners"])
    rec = out["index"]["search-papers"]
    assert rec["status"] == "ready" and rec["file"] is None and rec["agent"] is True
    assert rec["maker_tool"] is False
    assert not (dest / "search-papers").exists()
    assert "search-papers" not in out["expected"]
    assert registry.verify_rulers(dest, out["expected"]) == []


def test_builtin_path_maps_dashes_to_underscores(registry):
    assert registry.builtin_path("run-corners") == BUILTIN / "run_corners.py"
    assert registry.builtin_path("physics-budget") is None


def test_materialize_and_verify_rulers(registry, tmp_path):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest,
                               ["run-corners", "trace-model", "physics-budget"])
    assert set(out) == {"index", "expected"}
    record = out["index"]
    assert record["run-corners"]["status"] == "ready"
    assert record["run-corners"]["ruler"] is True
    assert record["trace-model"]["status"] == "missing"
    assert record["physics-budget"]["status"] == "missing"
    # only ready rulers have an expected checksum
    assert set(out["expected"]) == {"run-corners"}
    assert out["expected"]["run-corners"] == _sha(BUILTIN / "run_corners.py")
    copy = dest / "run-corners" / "run_corners.py"
    assert copy.exists()
    assert copy.stat().st_mode & 0o777 == 0o444
    assert registry.verify_rulers(dest, out["expected"]) == []

    # a modified ruler copy is caught
    copy.chmod(0o644)
    copy.write_text(copy.read_text() + "\n# tampered\n")
    problems = registry.verify_rulers(dest, out["expected"])
    assert problems == ["run-corners (file changed)"]


def _sha(path: Path) -> str:
    import hashlib
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_maker_cannot_hide_a_ruler_change_by_rewriting_tools_json(registry, tmp_path):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest, ["run-corners"])
    copy = dest / "run-corners" / "run_corners.py"
    copy.chmod(0o644)
    copy.write_text("print('tampered')\n")
    index = json.loads((dest / "tools.json").read_text())
    index["run-corners"]["sha256"] = _sha(copy)
    index["run-corners"]["ruler"] = False
    (dest / "tools.json").write_text(json.dumps(index))
    assert registry.verify_rulers(dest, out["expected"]) == ["run-corners (file changed)"]


def test_missing_ruler_file_is_reported(registry, tmp_path):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest, ["run-corners"])
    copy = dest / "run-corners" / "run_corners.py"
    copy.chmod(0o644)
    copy.unlink()
    assert registry.verify_rulers(dest, out["expected"]) == ["run-corners (file is missing)"]


@pytest.mark.parametrize("content", ["{not json", "[1, 2]", ""])
def test_malformed_tools_json_is_reported_not_raised(registry, tmp_path, content):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest, ["run-corners"])
    (dest / "tools.json").write_text(content)
    problems = registry.verify_rulers(dest, out["expected"])
    assert any(p.startswith("tools.json is malformed") for p in problems)
    assert "run-corners (file changed)" not in problems


def test_missing_tools_json_is_reported(registry, tmp_path):
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", FakeStore(), dest, ["run-corners"])
    (dest / "tools.json").unlink()
    problems = registry.verify_rulers(dest, out["expected"])
    assert problems == ["tools.json is missing from the tools folder"]


def test_same_file_name_tools_do_not_collide(registry, tmp_path):
    src_a = tmp_path / "a" / "helper.py"
    src_b = tmp_path / "b" / "helper.py"
    src_a.parent.mkdir()
    src_b.parent.mkdir()
    src_a.write_text("print('a')\n")
    src_b.write_text("print('b')\n")
    store = FakeStore({("o", "tools", "run-corners"): {"path": str(src_a)},
                       ("o", "tools", "check-rules"): {"path": str(src_b)}})
    dest = tmp_path / "t"
    out = registry.materialize("o", store, dest, ["run-corners", "check-rules"])
    assert (dest / "run-corners" / "helper.py").read_text() == "print('a')\n"
    assert (dest / "check-rules" / "helper.py").read_text() == "print('b')\n"
    assert registry.verify_rulers(dest, out["expected"]) == []


def test_materialize_prefers_the_page_path(registry, tmp_path):
    src = tmp_path / "my_run_corners.py"
    src.write_text("print('{\"ok\": true}')\n")
    store = FakeStore({("order-1", "tools", "run-corners"): {"path": str(src), "sha256": None}})
    dest = tmp_path / "tools"
    out = registry.materialize("order-1", store, dest, ["run-corners"])
    assert out["index"]["run-corners"]["path"] == str(src)
    assert (dest / "run-corners" / "my_run_corners.py").exists()
    assert out["expected"]["run-corners"] == _sha(src)
    assert registry.verify_rulers(dest, out["expected"]) == []


def test_page_checksum_is_the_expected_one(registry, tmp_path):
    src = tmp_path / "run_corners_src.py"
    src.write_text("print(1)\n")
    store = FakeStore({("o", "tools", "run-corners"): {"path": str(src), "sha256": "f" * 64}})
    out = registry.materialize("o", store, tmp_path / "t", ["run-corners"])
    assert out["expected"] == {"run-corners": "f" * 64}


def test_verify_rulers_detects_source_change(registry, tmp_path):
    src = tmp_path / "run_corners_src.py"
    src.write_text("print(1)\n")
    store = FakeStore({("o", "tools", "run-corners"): {"path": str(src)}})
    dest = tmp_path / "t"
    out = registry.materialize("o", store, dest, ["run-corners"])
    assert registry.verify_rulers(dest, out["expected"]) == []
    # the source changing after materialize does not affect the copy, which still matches
    src.write_text("print(2)\n")
    assert registry.verify_rulers(dest, out["expected"]) == []
    # a changed copy is caught against the hash taken from the source at materialize time
    copy = dest / "run-corners" / "run_corners_src.py"
    copy.chmod(0o644)
    copy.write_text("print(3)\n")
    assert registry.verify_rulers(dest, out["expected"]) == ["run-corners (file changed)"]


def test_may_change_rules(registry):
    trace_ops = {"id": "trace-ops", "tools": ["trace-model", "compare-to-reference"], "writes": ["orders", "tools"]}
    assert registry.may_change(trace_ops, "trace-model") is True           # a maker tool it lists and may write
    fake_builder = {"id": "fake", "tools": ["check-rules"], "writes": ["tools"]}
    assert registry.may_change(fake_builder, "check-rules") is False       # ruler, not a builder
    no_tools_write = {"id": "pick-process", "tools": ["physics-budget"], "writes": ["orders"]}
    assert registry.may_change(no_tools_write, "physics-budget") is False  # does not write tools
    not_listed = {"id": "trace-ops", "tools": ["trace-model"], "writes": ["tools"]}
    assert registry.may_change(not_listed, "compare-to-reference") is False
    # compare-to-reference is a ruler; trace-ops lists it and writes tools, but is not in its toolBuilders
    assert registry.may_change(trace_ops, "compare-to-reference") is False


def test_health_shape(registry):
    h = registry.health()
    assert set(h["programs"]) == {"ngspice", "klayout", "magic", "netgen", "claude", "gemini"}
    assert set(h["pdks"]) == {"sky130A", "ihp-sg13g2", "PDK_ROOT"}
    if HAS_NGSPICE:
        assert h["programs"]["ngspice"]


def test_maker_built_tool_under_runs_dir_is_materialized_not_builtin(tmp_path):
    runs = tmp_path / "runs"
    stored = runs / "order-1" / "pages" / "tools" / "run-corners" / "0123456789abcdef" / "run_corners.py"
    stored.parent.mkdir(parents=True)
    stored.write_text("print('made by the maker')\n")
    reg = ToolRegistry(load_blueprint(), builtin_dir=BUILTIN, runs_dir=runs)
    rel = "pages/tools/run-corners/0123456789abcdef/run_corners.py"
    store = FakeStore({("order-1", "tools", "run-corners"): {"path": rel, "sha256": None}})
    dest = tmp_path / "tools"
    out = reg.materialize("order-1", store, dest, ["run-corners"])
    copied = dest / "run-corners" / "run_corners.py"
    assert copied.read_text() == "print('made by the maker')\n"
    assert out["index"]["run-corners"]["path"] == str(stored)
    assert out["expected"]["run-corners"] == _sha(stored)
    assert reg.verify_rulers(dest, out["expected"]) == []


def test_relative_page_path_is_not_read_from_the_current_directory(tmp_path, monkeypatch):
    runs = tmp_path / "runs"
    runs.mkdir()
    cwd = tmp_path / "cwd"
    (cwd / "pages" / "tools" / "x").mkdir(parents=True)
    (cwd / "pages" / "tools" / "x" / "run_corners.py").write_text("wrong place\n")
    monkeypatch.chdir(cwd)
    reg = ToolRegistry(load_blueprint(), builtin_dir=BUILTIN, runs_dir=runs)
    store = FakeStore({("order-1", "tools", "run-corners"): {"path": "pages/tools/x/run_corners.py"}})
    out = reg.materialize("order-1", store, tmp_path / "t", ["run-corners"])
    assert out["index"]["run-corners"]["path"] == str(BUILTIN / "run_corners.py")


def test_health_reports_the_sandbox_tools(registry, monkeypatch):
    real = shutil.which

    def only(present):
        def which(name, *a, **k):
            if name in ("bwrap", "socat"):
                return f"/usr/bin/{name}" if name in present else None
            return real(name, *a, **k)
        return which

    monkeypatch.setattr(shutil, "which", only(("bwrap",)))
    assert registry.health()["sandbox"] == {"bwrap": "/usr/bin/bwrap", "socat": None, "available": False}
    monkeypatch.setattr(shutil, "which", only(("bwrap", "socat")))
    assert registry.health()["sandbox"] == {"bwrap": "/usr/bin/bwrap", "socat": "/usr/bin/socat", "available": True}
    monkeypatch.setattr(shutil, "which", only(()))
    assert registry.health()["sandbox"] == {"bwrap": None, "socat": None, "available": False}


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
