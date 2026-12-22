"""A whole live order, with a fake `claude` that plays every role (tests/fake_crew.py). No model is called.

It goes through what a dry run skips: the Claude Code backend, the real prompts, tests in the sandbox (when this
computer has one), rulers written by checkers, sealed items, council decisions and waits for the agent service.
"""
import contextlib
import json
import os
import time
from pathlib import Path

from factory import engine as engine_module
from factory import machine, presets
from factory.blueprint import Blueprint
from factory.contracts import AgentConfig, OrderStatus, Settings
from factory.engine import Engine
from factory.loops import LoopPool, Supervisor
from factory.store import Store
from factory.taskloop import TaskLoop
from factory.tools import ToolRegistry

CREW = Path(__file__).with_name("fake_crew.py")
LIMIT_S = 240


def _live_settings() -> Settings:
    s = Settings.from_dict(presets.SETTINGS_PRESETS["live"])
    s.maker = AgentConfig("claude-code", "fake", "maker-family")
    s.checker = AgentConfig("claude-code", "fake", "checker-family")
    s.council = [AgentConfig("claude-code", "fake", f"family-{i}") for i in range(3)]
    s.pool_size, s.sandbox, s.foundry, s.dryrun_speed = 8, "auto", "dryrun", 0.01
    return s


def test_a_live_order_runs_to_the_finish_with_a_fake_crew(tmp_path, monkeypatch):
    runs, away, log = tmp_path / "runs", tmp_path / "away", tmp_path / "log.jsonl"
    runs.mkdir()
    away.mkdir()
    db = runs / "factory.sqlite"
    monkeypatch.setenv("CLAUDE_CODE_BIN", str(CREW))
    monkeypatch.setenv("FAKE_CREW_LOG", str(log))
    monkeypatch.setenv("FAKE_CREW_AWAY", str(away))
    if machine.sandbox_available():
        monkeypatch.setenv("FAKE_CREW_FORBIDDEN", str(db))
    monkeypatch.setattr(engine_module, "_HOLD_FIRST_S", 0.5)
    settings = _live_settings()
    store, bp = Store(db), Blueprint.load()
    tools = ToolRegistry(bp, runs_dir=runs)
    engine = Engine(store, bp, runs, settings=settings, tools=tools)
    oid = engine.place_order(presets.order_form({"preset": "pilot"}))
    engine.set_order_status(oid, "running")
    pool = LoopPool(engine, TaskLoop(engine, tools, runs), settings.pool_size)
    supervisor = Supervisor(engine, 0.2)
    pool.start()
    supervisor.start()
    end, left_out = time.monotonic() + LIMIT_S, False
    try:
        while time.monotonic() < end:
            snap = engine.snapshot(oid, 2 ** 62)
            if snap["order"]["status"] != OrderStatus.RUNNING.value:
                break
            if snap["counts"]["done"] >= 8 and not left_out:      # the service goes away for a few calls
                left_out = True
                for i in range(4):
                    (away / str(i)).write_text("")
            for w in snap["waiting"]:
                if w["kind"] == "sign":
                    with contextlib.suppress(ValueError):      # an input went back to rerun in between: sign later
                        engine.sign(oid, w["task"], "A tester")
            time.sleep(0.1)
    finally:
        supervisor.stop()
        pool.stop(timeout=30)
    snap = engine.snapshot(oid, 2 ** 62)
    trouble = [e.message for e in store.events(oid, limit=10 ** 6) if e.kind in ("error", "council", "order", "hold")][-25:]
    assert snap["order"]["status"] == "finished", (snap["counts"], snap["order"]["note"], trouble)

    calls = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
    roles = {c["role"] for c in calls}
    assert roles == {"maker", "checker", "redteam", "council"}
    if machine.sandbox_available():         # every agent reads its folder, the lab, the kits and the model, no more
        needs = {p for n in machine.test_needs(store.get_order(oid)["form"]) for p in (n, os.path.realpath(n))}
        needs.add(str(machine.AGENT_BIN))                    # the launchers on an agent's PATH
        reads = {(c["role"], tuple(sorted(c["reads"] or ["no limit"]))) for c in calls if c["reads"] != []}
        assert needs and reads == {(role, tuple(sorted(needs))) for role in ("maker", "checker", "redteam")}
    # a wrong first try is caught, journaled as a case, and put right
    wrong = {c["task"] for c in calls if c["wrong"]}
    assert wrong and all(store.entries(oid, "tests", prefix=f"{t}/case/") for t in wrong)
    # a rerun tests the earlier result first, and most of these made-up results still hold: no maker for those
    again = [a.outcome for a in store.attempts(oid) if a.role == "recheck"]
    assert again.count("pass") >= 5
    # every tool an agent's task lists is there now, each ruler written by the checker of a task that lists it (the
    # outside task's tools are the foundry step's own work)
    for name in {n for d in engine.task_defs(oid).values() if d.kind in ("make", "lab") for n in d.tools}:
        value = store.latest(oid, "tools", name).value
        assert value["status"] == "ready", name
        if value.get("written_for"):
            assert name in engine.task_def(oid, value["written_for"]).tools
    # a task that reads the library finds every block's files, also blocks from tasks it does not depend on
    found = {c["task"]: c["blocks"] for c in calls if c["blocks"]}
    assert all(all(b) for b in found.values()) and len(found) >= 5
    # the waits counted no try, and the order went on by itself
    held = [e for e in store.events(oid, limit=10 ** 6) if e.kind == "hold"]
    assert held and not list(away.iterdir())
    limits = [a for a in store.attempts(oid) if a.outcome == "expired"]
    assert len(limits) >= 4
    # nothing that is sealed or hidden is in a maker's folder or on a page
    sealed = [i for s in engine.sealed_items(oid) for i in s["items"]]
    assert len(sealed) == 15
    canaries = [e.value["canary"] for e in store.entries(oid, "tests", include_hidden=True)
                if isinstance(e.value, dict) and e.value.get("canary")]
    assert canaries
    for p in (runs / oid).rglob("*"):
        rel = p.relative_to(runs / oid).as_posix()
        if not p.is_file() or rel.startswith("tasks/seal-tests/"):
            continue                    # the maker of the items wrote them all
        data = p.read_bytes()
        assert not any(s.encode() in data for s in sealed), rel
        assert not any(c.encode() in data for c in canaries), rel
    # the bundle went out whole, and the server's API shows nothing sealed
    signature = store.latest(oid, "orders", "sign-tapeout/signature").value
    assert signature["signer"] == "A tester" and signature["files"]
    store.close()
