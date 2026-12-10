"""Tests for the dry-run backend's round 2 rules (DESIGN §5.4): pages from meta["writes"], transcript.txt, cost."""
from __future__ import annotations

from factory.backends.dryrun import DryRunBackend
from factory.contracts import AgentCall, AgentConfig, Settings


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
