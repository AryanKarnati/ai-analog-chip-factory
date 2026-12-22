"""Tests for factory/loops.py (DESIGN.md §8.1). The task loop is a fake that posts a plain answer. No model calls."""
import threading
import time

import pytest

from factory.blueprint import Blueprint
from factory.contracts import Settings
from factory.engine import Engine
from factory.loops import LoopPool, Supervisor
from factory.store import Store
from factory.tools import ToolRegistry

EMPTY_ANSWER = {"summary": "made", "numbers": [], "artifacts": [], "library": [], "requests": [],
                "tools": [], "journal": [], "decision_needed": None}


class PostingTaskLoop:
    """Stands in for factory.taskloop.TaskLoop: posts an empty answer for the task it was given (seal-tests seals two
    made-up items)."""

    def __init__(self, engine, fail_first: int = 0, delay: float = 0.0):
        self.engine = engine
        self.calls: list[tuple[str, str, str]] = []
        self.fail_first = fail_first
        self.delay = delay
        self.lock = threading.Lock()

    def run(self, order_id, task_id, loop_id):
        with self.lock:
            self.calls.append((order_id, task_id, loop_id))
            failing = len(self.calls) <= self.fail_first
        if self.delay:
            time.sleep(self.delay)
        if failing:
            raise RuntimeError("the fake maker fell over")
        st = self.engine.state(order_id, task_id)
        answer, folder = dict(EMPTY_ANSWER), None
        if "seal-tests" in self.engine.task_def(order_id, task_id).tools:
            folder = self.engine.runs_dir / "fake-maker"
            folder.mkdir(parents=True, exist_ok=True)
            (folder / "items.json").write_text('["one", "two"]', encoding="utf-8")
            answer["seal"] = [{"file": "items.json"}]
        self.engine.post(order_id, task_id, loop_id, None, answer, dict(st.claim_inputs), folder)


@pytest.fixture
def engine(tmp_path, runs_dir):
    bp = Blueprint.load()
    store = Store(tmp_path / "loops.sqlite")
    eng = Engine(store, bp, runs_dir, Settings(), tools=ToolRegistry(bp))
    yield eng
    store.close()


def wait_for(predicate, timeout=20.0, step=0.02):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return True
        time.sleep(step)
    return predicate()


def sign_everything_waiting(engine, oid, stop: threading.Event):
    """The test plays the person: signs every person task the moment it waits."""
    while not stop.is_set():
        for w in engine.snapshot(oid, after_event=2 ** 62)["waiting"]:
            if w["kind"] == "sign":
                try:
                    engine.sign(oid, w["task"], "test")
                except ValueError:
                    pass
        time.sleep(0.02)


def test_pool_drives_an_order_to_the_finish(engine):
    oid = engine.place_order({"name": "Loop order", "model": "tiny"})
    loop = PostingTaskLoop(engine)
    pool = LoopPool(engine, loop, size=3)
    sup = Supervisor(engine, interval=0.05)
    stop = threading.Event()
    signer = threading.Thread(target=sign_everything_waiting, args=(engine, oid, stop), daemon=True)
    pool.start()
    sup.start()
    signer.start()
    try:
        assert wait_for(lambda: engine.snapshot(oid, after_event=2 ** 62)["finished"]), "order did not finish"
    finally:
        stop.set()
        signer.join(2)
        sup.stop()
        pool.stop(timeout=10)
    assert {c[1] for c in loop.calls} >= {"trace-ops", "define-evals"}
    assert all(t not in {c[1] for c in loop.calls} for t in ("sign-access", "sign-tapeout"))
    loops_used = {c[2] for c in loop.calls}
    assert loops_used <= {"loop-01", "loop-02", "loop-03"}
    assert engine.store.get_order(oid)["status"] == "finished"


def test_status_and_resize(engine):
    pool = LoopPool(engine, PostingTaskLoop(engine), size=2)
    assert pool.status() == []
    pool.start()
    try:
        ids = [s["loop"] for s in pool.status()]
        assert ids == ["loop-01", "loop-02"]
        assert all(s["alive"] for s in pool.status())
        assert all(set(s) == {"loop", "order", "task", "since", "alive"} for s in pool.status())

        pool.resize(4)
        assert [s["loop"] for s in pool.status()] == ["loop-01", "loop-02", "loop-03", "loop-04"]

        pool.resize(1)
        assert [s["loop"] for s in pool.status()] == ["loop-01"]
    finally:
        pool.stop(timeout=5)
    assert pool.status() == []


def test_a_loop_that_raises_keeps_running_and_the_task_is_freed(engine):
    oid = engine.place_order({"name": "Flaky order", "model": "tiny"})
    engine.set_order_status(oid, "running")
    loop = PostingTaskLoop(engine, fail_first=1)
    pool = LoopPool(engine, loop, size=1)
    sup = Supervisor(engine, interval=0.05)
    stop = threading.Event()
    signer = threading.Thread(target=sign_everything_waiting, args=(engine, oid, stop), daemon=True)
    pool.start()
    sup.start()
    signer.start()
    try:
        assert wait_for(lambda: engine.snapshot(oid, after_event=2 ** 62)["finished"]), "order did not finish"
        assert len(loop.calls) > 1
        assert all(s["alive"] for s in pool.status())
        errors = [e for e in engine.store.events(oid, limit=500) if e.kind == "error"]
        assert errors and "fake maker fell over" in errors[0].message
    finally:
        stop.set()
        signer.join(2)
        sup.stop()
        pool.stop(timeout=10)


def test_paused_order_is_not_claimed(engine):
    oid = engine.place_order({"name": "Paused order", "model": "tiny"})
    engine.set_order_status(oid, "paused")
    loop = PostingTaskLoop(engine)
    pool = LoopPool(engine, loop, size=2)
    pool.start()
    try:
        time.sleep(0.5)
    finally:
        pool.stop(timeout=5)
    assert loop.calls == []


def test_supervisor_expires_a_lease(engine):
    oid = engine.place_order({"name": "Lease order", "model": "tiny"})
    engine.set_order_status(oid, "running")
    task = engine.claim(oid, "loop-09")
    assert task is not None
    st = engine.state(oid, task)
    st.lease_expires = time.time() - 1          # the lease ran out
    engine.store.save_state(st)

    sup = Supervisor(engine, interval=0.05)
    sup.start()
    try:
        assert wait_for(lambda: engine.state(oid, task).lease is None)
    finally:
        sup.stop()
    assert engine.state(oid, task).status.value == "ready"
    assert any(e.kind == "lease" for e in engine.store.events(oid, limit=500))


def test_supervisor_tick_refreshes_open_orders(engine):
    oid = engine.place_order({"name": "Tick order", "model": "tiny"})
    engine.set_order_status(oid, "paused")
    sup = Supervisor(engine, interval=1.0)
    sup.tick()   # must not raise for a paused order
    assert engine.open_orders() == [oid]


class BlockingTaskLoop:
    """A task loop whose task only ends when cancel_all is called, like an agent that is still running."""

    def __init__(self):
        self.entered = threading.Event()
        self.cancelled = threading.Event()

    def run(self, order_id, task_id, loop_id):
        self.entered.set()
        self.cancelled.wait(30)

    def cancel_all(self):
        self.cancelled.set()


def test_stop_cancels_the_task_in_flight_before_joining(engine):
    oid = engine.place_order({"name": "Long order", "model": "tiny"})
    engine.set_order_status(oid, "running")
    loop = BlockingTaskLoop()
    pool = LoopPool(engine, loop, size=1)
    pool.start()
    assert loop.entered.wait(10), "the loop never picked up a task"
    t0 = time.monotonic()
    pool.stop(timeout=10)
    elapsed = time.monotonic() - t0
    assert loop.cancelled.is_set()
    assert elapsed < 5, elapsed
    assert pool.status() == []


def test_stop_works_when_the_task_loop_has_no_cancel_all(engine):
    pool = LoopPool(engine, object(), size=2)
    pool.start()
    pool.stop(timeout=5)
    assert pool.status() == []
