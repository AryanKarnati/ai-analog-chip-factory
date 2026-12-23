"""Tests for the tool registry (factory/tools/__init__.py) and the built-in tool scripts."""
from __future__ import annotations

import json
import os
import shutil
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

import factory
from factory.tools import AGENT_TOOLS, ToolRegistry

ROOT = Path(__file__).resolve().parent.parent
BUILTIN = ROOT / "assets" / "tools"
DATA = ROOT / "parallel" / "src" / "data.json"

HAS_NGSPICE = shutil.which("ngspice") is not None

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
