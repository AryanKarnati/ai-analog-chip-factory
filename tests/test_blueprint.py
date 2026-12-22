"""Tests for factory/blueprint.py: loading, tool and validation rules, and the work graph (step, rank, extra uses)."""
from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from factory.blueprint import Blueprint, Graph
from factory.contracts import TaskDef

ROOT = Path(__file__).resolve().parent.parent
GRAPH_JS = ROOT / "parallel" / "src" / "graph.js"
DATA_JSON = ROOT / "parallel" / "src" / "data.json"
DERIVED_JSON = ROOT / "parallel" / "src" / "data_derived.json"


@pytest.fixture(scope="module")
def bp() -> Blueprint:
    return Blueprint.load(DATA_JSON)


@pytest.fixture(scope="module")
def derived() -> dict:
    return json.loads(DERIVED_JSON.read_text(encoding="utf-8"))


def test_loads_65_tasks(bp: Blueprint) -> None:
    assert len(bp.task_list) == 65
    assert list(bp.tasks) == [t.id for t in bp.task_list]
    assert bp.stage_order == [s["id"] for s in bp.raw["stages"]]
    assert len(bp.stage_order) == 4


def test_validate_clean(bp: Blueprint) -> None:
    assert bp.validate() == []


def test_tool_names_and_maker_tools(bp: Blueprint) -> None:
    assert len(bp.tool_names()) == 40
    assert bp.tool_names() == sorted(bp.tool_names())
    assert len(bp.maker_tools) == 15


def test_ruler_and_builders(bp: Blueprint) -> None:
    assert bp.is_ruler("check-rules") is True
    assert bp.is_ruler("chip-sim") is False
    assert bp.tool_builders("physics-budget") == ["physics-budget"]
    assert "flow-check" in bp.tool_builders("precheck-gds")


def test_task_dicts_are_copies(bp: Blueprint) -> None:
    dicts = bp.task_dicts()
    assert dicts == bp.raw["tasks"]
    dicts[0]["name"] = "changed"
    assert bp.raw["tasks"][0]["name"] != "changed"


def test_req_ids_sorted(bp: Blueprint) -> None:
    ids = bp.req_ids()
    assert ids == sorted(set(ids))


def test_step_matches_derived(bp: Blueprint, derived: dict) -> None:
    g = Graph(bp.task_list, bp.stage_order)
    assert g.step == derived["step"]
    assert g.max_step == 13


def test_per_step_counts_match_derived(bp: Blueprint, derived: dict) -> None:
    g = Graph(bp.task_list, bp.stage_order)
    counts: dict[int, int] = {}
    for s in g.step.values():
        counts[s] = counts.get(s, 0) + 1
    expected = {int(k): v for k, v in derived["summary"]["perStep"].items()}
    assert counts == expected


def _graph_js_rank(tmp_path: Path) -> list[str]:
    """Run graph.js's own derived-structure and RANK code (lines from `const feeds` to the RANK comparator) under node."""
    src = GRAPH_JS.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(src) if "const feeds = {}" in line)
    end = next(i for i, line in enumerate(src) if "(a < b ? -1 : a > b ? 1 : 0));" in line)
    preamble = (
        "const fs = require('fs');\n"
        "const spec = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));\n"
        "const T = spec.tasks;\n"
        "const byId = {};\n"
        "T.forEach(t => { byId[t.id] = t; });\n"
        "const stageById = {};\n"
        "spec.stages.forEach((s, i) => { s.idx = i; stageById[s.id] = s; });\n"
    )
    body = "\n".join(src[start:end + 1])
    script = tmp_path / "rank_check.js"
    script.write_text(preamble + body + "\nconsole.log(JSON.stringify(RANK));\n", encoding="utf-8")
    out = subprocess.run(
        [shutil.which("node"), str(script), str(DATA_JSON)],
        capture_output=True, text=True, check=True, timeout=60,
    )
    return json.loads(out.stdout)


def test_rank_matches_graph_js(bp: Blueprint, tmp_path: Path) -> None:
    if shutil.which("node") is None:
        pytest.skip("node is not installed")
    g = Graph(bp.task_list, bp.stage_order)
    assert g.rank == _graph_js_rank(tmp_path)


def test_extra_uses_shows_in_used_by_and_dependents(bp: Blueprint) -> None:
    stage = bp.stage_order[0]
    lane = bp.stages[stage]["lanes"][0]["id"]
    lab = TaskDef(id="lab-q24", name="lab-q24", stage=stage, lane=lane, flow=(1, 1), kind="lab", dynamic=True)
    tasks = [*bp.task_list, lab]
    g = Graph(tasks, bp.stage_order, extra_uses={"plan-current": ["lab-q24"]})
    assert "plan-current" in g.used_by["lab-q24"]
    assert "lab-q24" in g.uses_of("plan-current")
    assert "plan-current" in g.dependents("lab-q24")
    plain = Graph(tasks, bp.stage_order)
    assert "plan-current" not in plain.used_by["lab-q24"]


def test_dependents_have_no_duplicates(bp: Blueprint) -> None:
    g = Graph(bp.task_list, bp.stage_order)
    for tid in bp.tasks:
        deps = g.dependents(tid)
        assert len(deps) == len(set(deps))


def test_critical_contains_finish_tasks(bp: Blueprint) -> None:
    g = Graph(bp.task_list, bp.stage_order)
    assert "foundry-accept" in g.critical
    assert "sign-tapeout" in g.critical


def test_cycle_raises_value_error(bp: Blueprint) -> None:
    stage = bp.stage_order[0]
    lane = bp.stages[stage]["lanes"][0]["id"]

    def task(tid: str, need: str) -> TaskDef:
        return TaskDef(id=tid, name=tid, stage=stage, lane=lane, flow=(1, 1), kind="make", needs=(need,))

    with pytest.raises(ValueError):
        Graph([task("a", "b"), task("b", "a")], bp.stage_order)


def test_before_is_everything_upstream_except_what_runs_after(bp: Blueprint) -> None:
    """DESIGN 5.5 T: what must hold still before a signature. A lab task that a signature's own input asked for, but
    that needs the signature first, is left out: the two would wait for each other."""
    graph = Graph(bp.task_list, bp.stage_order)
    assert graph.before("sign-access") == ["survey-prior"]
    before = graph.before("foundry-accept")
    assert {"sign-tapeout", "finish-gdsii", "attn-layout", "lab-kv", "trace-ops"} <= set(before)
    assert "foundry-accept" not in before and before == [t for t in graph.rank if t in before]
    asked = Graph(bp.task_list, bp.stage_order, extra_uses={"survey-prior": ["lab-kv", "define-evals"]})
    assert "sign-access" in asked.tasks["lab-kv"].needs
    assert set(asked.before("sign-access")) == {"survey-prior", "define-evals"}
