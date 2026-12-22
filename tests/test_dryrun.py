"""Tests for the dry-run backend's round 2 rules (DESIGN §5.4): pages from meta["writes"], transcript.txt, cost."""
from __future__ import annotations

import json
import subprocess
import sys

from factory.backends.dryrun import DryRunBackend
from factory.contracts import RULER_OPTIONS, AgentCall, AgentConfig, Settings


def _maker(tmp_path, writes, cost=0.25):
    settings = Settings(dryrun_speed=0.001, dryrun_cost_usd=cost, dryrun_request_rate=0.0)
    backend = DryRunBackend(AgentConfig(), settings)
    meta = {"try": 1, "approach": 0, "kind": "make", "rung": "guess"}
    if writes is not None:
        meta["writes"] = list(writes)
    call = AgentCall(role="maker", order_id="order-1", task_id="t1", prompt="", workdir=tmp_path / "w", meta=meta)
    return backend.run(call), call


def test_numbers_go_to_orders_when_the_task_writes_orders(tmp_path):
    result, _ = _maker(tmp_path, ["library", "orders"])
    assert result.ok
    assert result.data["numbers"] and all(n["page"] == "orders" for n in result.data["numbers"])


def test_numbers_go_to_the_first_writable_page_without_orders(tmp_path):
    result, _ = _maker(tmp_path, ["tests", "library"])
    assert {n["page"] for n in result.data["numbers"]} == {"tests"}


def test_no_numbers_when_the_task_writes_no_page(tmp_path):
    result, _ = _maker(tmp_path, [])
    assert result.ok and result.data["numbers"] == []


def test_without_a_writes_key_numbers_go_to_orders(tmp_path):
    result, _ = _maker(tmp_path, None)
    assert {n["page"] for n in result.data["numbers"]} == {"orders"}


def test_every_call_writes_a_short_transcript_and_reports_the_cost(tmp_path):
    result, call = _maker(tmp_path, ["orders"], cost=0.25)
    text = (call.workdir / "transcript.txt").read_text(encoding="utf-8")
    assert "dry run: maker for t1" in text
    assert "posted numbers to: orders" in text
    assert result.cost_usd == 0.25


def test_checker_and_council_calls_also_report_the_configured_cost(tmp_path):
    settings = Settings(dryrun_cost_usd=0.6)
    backend = DryRunBackend(AgentConfig(), settings)
    call = AgentCall(role="checker", order_id="o", task_id="t", prompt="", workdir=tmp_path / "c", meta={"try": 1})
    result = backend.run(call)
    assert result.cost_usd == 0.6
    assert (call.workdir / "transcript.txt").is_file()


# ───────────────────────── round 4 mechanisms (DESIGN §5.5 A, G, H) ─────────────────────────

def _maker_meta(tmp_path, name="w", **extra):
    settings = Settings(dryrun_speed=0.001, dryrun_cost_usd=0.1, dryrun_request_rate=0.0)
    backend = DryRunBackend(AgentConfig(), settings)
    meta = {"try": 1, "approach": 0, "kind": "make", "rung": "guess", "writes": ["orders"], **extra}
    call = AgentCall(role="maker", order_id="order-1", task_id="t1", prompt="", workdir=tmp_path / name, meta=meta)
    return backend.run(call), call


def test_missing_tools_are_written_and_listed(tmp_path):
    result, call = _maker_meta(tmp_path, missing_tools=["trace-model", "compare-to-reference"])
    assert result.ok
    tools = result.data["tools"]
    assert [t["name"] for t in tools] == ["trace-model", "compare-to-reference"]
    assert tools[0]["file"] == "outputs/trace_model.py"
    assert all(t["description"] for t in tools)
    for t in tools:
        path = call.workdir / t["file"]
        assert path.is_file()
        out = subprocess.run([sys.executable, str(path)], capture_output=True, text=True, check=True).stdout
        assert json.loads(out) == {"ok": True, "dryrun": True}
        help_out = subprocess.run([sys.executable, str(path), "--help"], capture_output=True, text=True)
        assert help_out.returncode == 0 and json.loads(help_out.stdout)["tool"] == t["name"]


def test_missing_tools_not_listed_when_the_answer_fails(tmp_path):
    # Find a try that fails: maker failures only happen before the last try, so try 1 with a high fail rate.
    settings = Settings(dryrun_speed=0.001, dryrun_cost_usd=0.1, dryrun_request_rate=0.0)
    sim = {"duration": {"make": 0.01}, "jitter": 0.0, "fail": {"make": 1.0}, "maxTries": 3}
    backend = DryRunBackend(AgentConfig(), settings, sim=sim)
    call = AgentCall(role="maker", order_id="order-1", task_id="t1", prompt="", workdir=tmp_path / "f",
                     meta={"try": 1, "approach": 0, "kind": "make", "writes": ["orders"],
                           "missing_tools": ["check-em"]})
    result = backend.run(call)
    assert result.ok and result.data["numbers"][0]["value"] == 0
    assert result.data["tools"] == []
    assert (call.workdir / "outputs" / "check_em.py").is_file(), "the script is still written"


def test_no_tools_key_without_missing_tools(tmp_path):
    result, _ = _maker_meta(tmp_path)
    assert result.data["tools"] == []
    assert "seal" not in result.data


def test_seal_writes_twenty_fixed_prompts_and_names_them(tmp_path):
    result, call = _maker_meta(tmp_path, "a", seal=True)
    assert result.data["seal"] == [{"file": "outputs/prompts.json", "hidden_share": 0.5}]
    assert "outputs/prompts.json" not in result.data["artifacts"]
    prompts = json.loads((call.workdir / "outputs" / "prompts.json").read_text())
    assert len(prompts) == 20
    assert all(len(p) > 40 and "t1" in p for p in prompts)
    assert len(set(prompts)) == 20
    # the same on every try and every seed
    _, call2 = _maker_meta(tmp_path, "b", seal=True)
    assert (call2.workdir / "outputs" / "prompts.json").read_text() == (call.workdir / "outputs" / "prompts.json").read_text()


def test_lower_rung_estimate_is_drawn_near_the_earlier_value(tmp_path):
    base, _ = _maker_meta(tmp_path, "plain")
    result, _ = _maker_meta(tmp_path, "lower", lower=[{"key": "pick-plan/mvm_energy_pj", "value": 100.0, "rung": "ref"}])
    est = next(n for n in result.data["numbers"] if n["name"] == "estimate")
    assert est["checks"] == "pick-plan/mvm_energy_pj"
    assert 60.0 <= est["value"] <= 140.0
    # the failure and the number of tries are the same as without the key (older draws do not change)
    assert result.data["numbers"][0]["value"] == base.data["numbers"][0]["value"]


def test_lower_draw_comes_after_the_older_draws(tmp_path):
    # with and without the key, every draw before the estimate is the same, so the other fields match exactly
    plain, _ = _maker_meta(tmp_path, "p2", council_rule="Which way?")
    lowered, _ = _maker_meta(tmp_path, "l2", council_rule="Which way?",
                             lower=[{"key": "x/y", "value": 5.0, "rung": "ref"}])
    assert plain.data["decision_needed"] == lowered.data["decision_needed"]
    assert plain.data["requests"] == lowered.data["requests"]


def test_rerun_posts_the_same_estimate(tmp_path):
    first, _ = _maker_meta(tmp_path, "r1")
    again, _ = _maker_meta(tmp_path, "r2", rerun=True)
    est = lambda r: next(n for n in r.data["numbers"] if n["name"] == "estimate")["value"]  # noqa: E731
    assert est(first) == est(again)


def test_checker_writes_missing_rulers_that_answer_help_and_selftest(tmp_path):
    settings = Settings(dryrun_cost_usd=0.1)
    backend = DryRunBackend(AgentConfig(), settings)
    call = AgentCall(role="checker", order_id="o", task_id="t", prompt="", workdir=tmp_path / "c",
                     meta={"try": 1, "missing_rulers": ["check-em", "seal-tests"]})
    result = backend.run(call)
    assert result.ok
    assert [r["name"] for r in result.data["rulers"]] == ["check-em", "seal-tests"]
    assert result.data["rulers"][0]["file"] == "rulers/check_em.py"
    for r in result.data["rulers"]:
        path = call.workdir / r["file"]
        assert path.is_file()
        for flag in ("--help", "--selftest"):
            proc = subprocess.run([sys.executable, str(path), flag], capture_output=True, text=True)
            assert proc.returncode == 0, flag
            assert isinstance(json.loads(proc.stdout), dict)
        out = subprocess.run([sys.executable, str(path)], capture_output=True, text=True, check=True).stdout
        assert json.loads(out)["ok"] is True


def test_checker_without_missing_rulers_has_no_rulers_key(tmp_path):
    backend = DryRunBackend(AgentConfig(), Settings())
    call = AgentCall(role="checker", order_id="o", task_id="t", prompt="", workdir=tmp_path / "c2", meta={"try": 1})
    assert "rulers" not in backend.run(call).data


def test_council_vote_can_pick_each_ruler_option(tmp_path):
    seen = set()
    for i in range(40):
        backend = DryRunBackend(AgentConfig(), Settings(dryrun_seed=f"s{i}"))
        call = AgentCall(role="council", order_id="o", task_id="t", prompt="", workdir=tmp_path / f"v{i}",
                         meta={"council_step": "vote", "options": list(RULER_OPTIONS), "seat": "dryrun-a"})
        seen.add(backend.run(call).data["choice"])
    assert seen == set(RULER_OPTIONS)


def test_a_rerun_keeps_the_earlier_result_as_often_as_the_blueprint_says(tmp_path, monkeypatch):
    """sim.staleKeep: that share of the reruns finds that the earlier result still holds."""
    settings = Settings(dryrun_speed=0.0001)
    backend = DryRunBackend(settings.checker, settings)
    held = 0
    for i in range(12):
        work = tmp_path / str(i)
        call = AgentCall(role="checker", order_id="o", task_id=f"task-{i}", prompt="", workdir=work, schema={},
                         timeout_s=5, max_budget_usd=1.0, meta={"try": 1, "canary": "c", "run": 2})
        assert backend.run(call).ok
        (work / "outputs").mkdir()
        (work / "result.json").write_text('{"numbers": [{"name": "dryrun_ok", "value": 1}]}')
        codes = {}
        for run in (0, 2):                     # an earlier result, and one made on this run
            (work / "outputs" / "dryrun.json").write_text(json.dumps({"ok": True, "run": run}))
            out = subprocess.run([sys.executable, str(work / "tests" / "open" / "test_open.py")], cwd=work,
                                 capture_output=True, text=True)
            codes[run] = out.returncode
        assert codes[2] == 0, "a result made now always passes"
        held += codes[0] == 0
    assert 2 <= held <= 10                     # 0.5 of 12, and the draw never changes
