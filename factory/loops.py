"""The loop pool (DESIGN.md §8.1): maker loops that take ready tasks from running orders, and the supervisor
that expires leases on open orders. Each loop is a thread; the work itself is `taskloop.run`."""
from __future__ import annotations

import logging
import threading
import time

log = logging.getLogger("factory.loops")

IDLE_S = 0.2
SUPERVISE_S = 1.0


class _Loop:
    """One loop thread and what it is doing right now."""

    def __init__(self, loop_id: str) -> None:
        self.id = loop_id
        self.stop = threading.Event()
        self.order: str | None = None
        self.task: str | None = None
        self.since: float | None = None
        self.thread: threading.Thread | None = None


class LoopPool:
    """`size` loops named loop-01, loop-02 ... Each takes one ready task at a time from a running order."""

    def __init__(self, engine, taskloop, size: int) -> None:
        self.engine = engine
        self.taskloop = taskloop
        self._size = max(0, int(size))
        self._lock = threading.RLock()
        self._loops: dict[str, _Loop] = {}       # the loops that should be working
        self._retiring: dict[str, _Loop] = {}    # stopped by resize, still finishing a task
        self._rr = 0                             # round-robin cursor over running orders
        self._running = False

    # ───────────────────────── lifecycle ─────────────────────────

    def start(self) -> None:
        with self._lock:
            self._running = True
            for _ in range(self._size - len(self._loops)):
                self._spawn()

    def stop(self, timeout: float = 10) -> None:
        """Cancel the agents in flight, ask every loop to stop, then wait up to `timeout` seconds in total."""
        cancel_all = getattr(self.taskloop, "cancel_all", None)
        if callable(cancel_all):
            try:
                cancel_all()
            except Exception:
                log.exception("could not cancel the agents in flight")
        with self._lock:
            self._running = False
            everyone = list(self._loops.values()) + list(self._retiring.values())
            self._loops.clear()
            self._retiring.clear()
        for rec in everyone:
            rec.stop.set()
        deadline = time.monotonic() + timeout
        for rec in everyone:
            if rec.thread is not None and rec.thread is not threading.current_thread():
                rec.thread.join(max(0.0, deadline - time.monotonic()))

    def resize(self, n: int) -> None:
        """Add loops, or stop the highest-numbered ones (each finishes its current task first)."""
        n = max(0, int(n))
        with self._lock:
            self._size = n
            if not self._running:
                return
            while len(self._loops) < n:
                self._spawn()
            for loop_id in sorted(self._loops, reverse=True)[: max(0, len(self._loops) - n)]:
                rec = self._loops.pop(loop_id)
                rec.stop.set()
                self._retiring[loop_id] = rec

    def status(self) -> list[dict]:
        with self._lock:
            loops = sorted(self._loops.values(), key=lambda r: r.id)
            return [{"loop": r.id, "order": r.order, "task": r.task, "since": r.since,
                     "alive": r.thread is not None and r.thread.is_alive()} for r in loops]

    # ───────────────────────── internals ─────────────────────────

    def _spawn(self) -> None:
        """Start the lowest free loop-NN id. A retiring loop with the same id is not reused until its thread ends."""
        n = 1
        while True:
            loop_id = f"loop-{n:02d}"
            busy = loop_id in self._loops or (loop_id in self._retiring and self._retiring[loop_id].thread
                                              and self._retiring[loop_id].thread.is_alive())
            if not busy:
                break
            n += 1
        rec = _Loop(loop_id)
        self._loops[loop_id] = rec
        rec.thread = threading.Thread(target=self._run, args=(rec,), name=loop_id, daemon=True)
        rec.thread.start()

    def _next_order(self, orders: list[str]) -> str:
        with self._lock:
            order = orders[self._rr % len(orders)]
            self._rr += 1
            return order

    def _run(self, rec: _Loop) -> None:
        while not rec.stop.is_set():
            try:
                orders = self.engine.running_orders()
                if not orders:
                    rec.stop.wait(IDLE_S)
                    continue
                order = self._next_order(orders)
                task = self.engine.claim(order, rec.id)
                if task is None:
                    rec.stop.wait(IDLE_S)
                    continue
            except Exception as e:  # the loop must keep running whatever happens
                log.exception("%s could not claim a task", rec.id)
                rec.stop.wait(IDLE_S)
                continue
            rec.order, rec.task, rec.since = order, task, time.time()
            try:
                self.taskloop.run(order, task, rec.id)
            except Exception as e:  # logged as an event; the task goes back to ready, the loop keeps going
                log.exception("%s failed on %s", rec.id, task)
                try:
                    self.engine.log(order, "error", f"{rec.id} stopped on {task} with an error: {e}",
                                    task_id=task, loop=rec.id)
                except Exception:
                    log.exception("could not write the error event")
                try:
                    self.engine.release(order, task, rec.id, "The loop hit an error, so the task is free again.")
                except Exception:
                    pass  # the loop no longer holds the task (it was posted, or it went to the foundry)
            finally:
                rec.order = rec.task = rec.since = None


class Supervisor:
    """Every `interval` seconds, refresh each open order (expires leases, derives statuses, finishes orders)."""

    def __init__(self, engine, interval: float = SUPERVISE_S) -> None:
        self.engine = engine
        self.interval = interval
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self._thread is not None and self._thread.is_alive():
            return
        self._stop.clear()
        self._thread = threading.Thread(target=self._run, name="supervisor", daemon=True)
        self._thread.start()

    def stop(self, timeout: float = 5) -> None:
        self._stop.set()
        if self._thread is not None and self._thread is not threading.current_thread():
            self._thread.join(timeout)
        self._thread = None

    def tick(self) -> None:
        for oid in self.engine.open_orders():
            try:
                self.engine.refresh(oid)
            except Exception:
                log.exception("refresh failed for %s", oid)

    def _run(self) -> None:
        while not self._stop.is_set():
            self.tick()
            self._stop.wait(self.interval)
