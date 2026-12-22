"""End to end: a whole order with the real engine, TaskLoop and dry-run backends (DESIGN.md §10 acceptance 3).

Several threads act as maker loops: they claim, run tasks through TaskLoop, and sign the person tasks as they appear.
No model is called.
"""
from __future__ import annotations

import threading
import time

from factory.blueprint import Blueprint
from factory.contracts import Settings, Status
from factory.engine import Engine
from factory.store import Store
from factory.taskloop import TaskLoop
from factory.tools import ToolRegistry

POOL = 6
BUDGET_S = 120


def _sign_waiting(eng, oid: str) -> None:
    for w in eng.snapshot(oid)["waiting"]:
        if w["kind"] == "sign":
            try:
                eng.sign(oid, w["task"], "e2e")
            except ValueError:
                pass  # another loop signed it first


def _loop(eng, loop: TaskLoop, oid: str, name: str, deadline: float) -> None:
    while time.monotonic() < deadline and eng.store.get_order(oid)["status"] != "finished":
        tid = eng.claim(oid, name)
        if tid is not None:
            loop.run(oid, tid, name)
        else:
            _sign_waiting(eng, oid)
            time.sleep(0.05)


def test_whole_order_finishes_with_dryrun_backends(tmp_path):
    bp = Blueprint.load()
    settings = Settings(dryrun_speed=0.001, approaches=1, dryrun_request_rate=0.05, pool_size=POOL,
                        heartbeat_s=0.5)
    store = Store(tmp_path / "factory.sqlite")
    runs = tmp_path / "runs"
    try:
        tools = ToolRegistry(bp, runs_dir=runs)
        eng = Engine(store, bp, runs, settings, tools=tools)
        loop = TaskLoop(eng, tools, runs)
        oid = eng.place_order({"model": "tiny test model", "name": "End to end"})

        deadline = time.monotonic() + BUDGET_S
        threads = [threading.Thread(target=_loop, args=(eng, loop, oid, f"loop-{i:02d}", deadline), daemon=True)
                   for i in range(POOL)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=max(0.0, deadline - time.monotonic()) + 5)

        snap = eng.snapshot(oid)
        assert snap["finished"], (f"not finished after {BUDGET_S} s: {snap['counts']} "
                                  f"status={eng.store.get_order(oid)['status']} hold={eng.holding(oid)}")

        graph = eng.graph(oid)
        for tid in graph.tasks:
            st = eng.state(oid, tid)
            assert st.status is Status.DONE and not st.stale, f"{tid} is {st.status.value}"
        events = store.events(oid, after_id=0, limit=10**6)
        finishes = [e for e in events if e.kind == "finish"]
        assert finishes and finishes[-1].message == snap["finish_text"] == eng.finish_text(oid)
        assert finishes[-1].message.startswith("Dry run finished"), "a dry run must not claim a printable chip"
        assert any(e.kind == "fail" for e in events)
        assert any(e.kind == "stale" for e in events)
        assert store.entries(oid, "journal"), "the journal page is empty"

        for tid, d in graph.tasks.items():
            if d.kind in ("make", "lab"):
                assert store.latest(oid, "tests", f"{tid}/open") is not None, f"no open test for {tid}"
                assert store.latest(oid, "tests", f"{tid}/hidden", include_hidden=True) is not None, \
                    f"no hidden test for {tid}"

        folders = [p for p in (runs / oid / "tasks").glob("*/try-*/approach-*") if p.is_dir()]
        assert folders, "no maker folders were made"
        leaks = _hidden_leaks(eng, store, oid, folders)
        assert not leaks, f"hidden canaries or sealed items reached a maker folder: {leaks[:5]}"
        decisions = [e for e in store.entries(oid, "tests", include_hidden=True, latest_only=False)
                     if "/decision/" in e.key]
        reruns = [p for p in folders if (p / "previous").is_dir()]
        assert decisions or reruns, "no council decision and no rerun happened"

        blocks = sorted(e.key for e in store.entries(oid, "library") if "/" not in e.key)
        second = eng.place_order({"model": "tiny test model", "name": "The next one"})
        assert blocks and sorted(e.key for e in store.entries(second, "library")) == blocks, \
            "the next order starts with the blocks of this one"
        assert eng.claim(second, "loop-00") is not None
        assert any("RERUN" in (p / "TASK.md").read_text(encoding="utf-8") for p in folders), \
            "no maker prompt has a RERUN section"
    finally:
        store.close()


def _hidden_leaks(eng, store, oid: str, folders) -> list[str]:
    """Maker files that hold a hidden canary, or a hidden sealed item that the open part does not also give out.
    The folders of the task that wrote the sealed list are left out: that maker made the whole list (§5.5 H)."""
    import json
    needles = [e.value["canary"].encode("utf-8")
               for e in store.entries(oid, "tests", include_hidden=True, latest_only=False)
               if e.hidden and isinstance(e.value, dict) and e.value.get("canary")]
    shown: set[str] = set()
    for folder in folders:
        for path in folder.rglob("sealed-open-*"):
            try:
                items = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                continue
            shown.update(i if isinstance(i, str) else json.dumps(i, ensure_ascii=False) for i in items or [])
    for entry in eng.sealed_items(oid):
        for item in entry["items"]:
            text = item if isinstance(item, str) else json.dumps(item, ensure_ascii=False)
            if len(text) > 40 and text not in shown:
                needles += [text.encode("utf-8"), json.dumps(text)[1:-1].encode("ascii")]
    sealers = {e["task"] for e in eng.sealed_items(oid)}     # a sealing maker wrote the whole list itself
    hits = []
    for folder in folders:
        if folder.parent.parent.name in sealers:
            continue
        for path in folder.rglob("*"):
            if path.is_file() and any(n in path.read_bytes() for n in needles):
                hits.append(str(path))
    return hits


CAP_BUDGET_S = 180
PARK_RESUMES = 10          # a starved budget parks the order now and then; a person resumes it


def test_whole_order_with_a_dry_run_cost_reaches_the_cap_and_finishes(tmp_path):
    """Each dry-run call costs 0.5 against a cap of 1.0: one try uses the whole cap, so every failed first try reaches
    the council. A parked order is resumed, as a person would (at most PARK_RESUMES times)."""
    bp = Blueprint.load()
    settings = Settings(dryrun_speed=0.001, approaches=1, dryrun_request_rate=0.0, pool_size=POOL,
                        heartbeat_s=0.5, dryrun_cost_usd=0.5, cap_usd=1.0)
    store = Store(tmp_path / "factory.sqlite")
    runs = tmp_path / "runs"
    try:
        tools = ToolRegistry(bp, runs_dir=runs)
        eng = Engine(store, bp, runs, settings, tools=tools)
        loop = TaskLoop(eng, tools, runs)
        oid = eng.place_order({"model": "tiny test model", "name": "Cap test"})

        deadline = time.monotonic() + CAP_BUDGET_S
        threads = [threading.Thread(target=_loop, args=(eng, loop, oid, f"loop-{i:02d}", deadline), daemon=True)
                   for i in range(POOL)]
        for t in threads:
            t.start()
        resumes = 0
        while time.monotonic() < deadline and not eng.snapshot(oid)["finished"]:
            if store.get_order(oid)["status"] == "parked" and resumes < PARK_RESUMES:
                eng.set_order_status(oid, "running", "Resumed by the test.")
                resumes += 1
            time.sleep(0.05)
        for t in threads:
            t.join(timeout=max(0.0, deadline - time.monotonic()) + 5)

        snap = eng.snapshot(oid)
        assert snap["finished"], f"not finished after {CAP_BUDGET_S} s: {snap['counts']} resumes={resumes}"
        council_records = [rec for tid in eng.graph(oid).tasks for rec in store.council(oid, tid)]
        assert council_records, "the spend cap should reach the council"
    finally:
        store.close()
