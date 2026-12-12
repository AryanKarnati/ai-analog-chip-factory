"""The work graph engine (DESIGN.md §4): statuses, leases, posts, staleness, signatures, requests, the finish line.

Every public method holds `self._lock`. Writes that belong together run inside `store.transaction()`.
Statuses are only decided by `_derive` (via `refresh`); nothing else sets READY/BLOCKED/DONE/PERSON.
"""
from __future__ import annotations

import copy
import hashlib
import os
import re
import threading
import time
from dataclasses import asdict
from pathlib import Path

from factory.blueprint import Blueprint, Graph
from factory.contracts import (
    COUNCIL_CAP_OPTIONS,
    FOUNDRY_LEASE,
    NAME_RE,
    RESERVED_NAMES,
    Entry,
    Event,
    OrderStatus,
    Settings,
    Status,
    Step,
    TaskDef,
    TaskState,
)
from factory.store import Store


class LeaseLost(Exception):
    """The loop no longer holds the task's lease (it ran out, or the task went to another loop)."""


_SIGN_MSG = {
    "sign-access": "sign-access was signed by a person. The process kits and tool licences arrive.",
    "sign-tapeout": "sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked.",
}
_NO_QUORUM = "The council could not reach a quorum."
_STEP_FOR = {
    Status.BLOCKED: Step.LOCKED,
    Status.READY: Step.READY,
    Status.PERSON: Step.SIGN,
    Status.DONE: Step.DONE,
}
_COUNT_KEY = {
    Status.DONE: "done",
    Status.ACTIVE: "active",
    Status.READY: "ready",
    Status.BLOCKED: "blocked",
    Status.PERSON: "person",
}


def _done(st: TaskState) -> bool:
    """DONE for an input: posted, not stale, not active."""
    return st.result_version >= 1 and not st.stale and st.status is not Status.ACTIVE


class Engine:
    """Holds the order graph state: who may run, what is stale, what is waiting for a person."""

    def __init__(self, store: Store, blueprint: Blueprint, runs_dir: Path,
                 settings: Settings | None = None, tools=None) -> None:
        self.store = store
        self.blueprint = blueprint
        self.runs_dir = Path(runs_dir)
        self._lock = threading.RLock()
        self._tools = tools
        self._graphs: dict[str, Graph] = {}
        # refresh cache: orders whose states changed since the last full refresh, and per order the earliest
        # lease expiry seen by that refresh (None = no loop holds a lease). An order missing from _cache gets a full one.
        self._dirty: set[str] = set()
        self._cache: dict[str, float | None] = {}
        if settings is not None:
            self.settings = settings
        else:
            saved = store.get_settings()
            self.settings = Settings.from_dict(saved) if saved is not None else Settings()

    # ───────────────────────── small helpers ─────────────────────────

    def _registry(self):
        if self._tools is None:
            from factory.tools import ToolRegistry  # imported lazily: the module may be built separately
            self._tools = ToolRegistry(self.blueprint, runs_dir=self.runs_dir)
        return self._tools

    def _order(self, order_id: str) -> dict:
        o = self.store.get_order(order_id)
        if o is None:
            raise KeyError(order_id)
        return o

    def _states(self, order_id: str) -> dict[str, TaskState]:
        return {s.task_id: s for s in self.store.list_states(order_id)}

    def _deps(self, graph: Graph, task_id: str) -> list[str]:
        """needs, then uses and extra uses: every task whose version this task stands on."""
        out = list(graph.tasks[task_id].needs)
        for u in graph.uses_of(task_id):
            if u not in out:
                out.append(u)
        return out

    def _current_versions(self, order_id: str, task_id: str) -> dict[str, int]:
        graph = self.graph(order_id)
        states = self._states(order_id)
        return {dep: states[dep].result_version for dep in self._deps(graph, task_id)}

    def _require_lease(self, order_id: str, task_id: str, loop_id: str) -> None:
        st = self.store.get_state(order_id, task_id)
        if st.status is not Status.ACTIVE or st.lease != loop_id:
            raise LeaseLost(f"{loop_id} no longer holds {task_id}.")

    def _log(self, order_id: str, kind: str, message: str, task_id: str | None = None,
             loop: str | None = None, data: dict | None = None) -> int:
        return self.store.add_event(Event(order_id=order_id, kind=kind, message=message,
                                          task_id=task_id, loop=loop, data=data or {}))

    def _mark(self, order_id: str) -> None:
        """A state of this order changed in a way refresh must see: the next refresh does a full pass."""
        self._dirty.add(order_id)

    def home_page(self, order_id: str, task_id: str) -> str | None:
        """The page that holds a task's summary and artifacts (orders if it writes orders, else its first page)."""
        return self._default_page(self.task_def(order_id, task_id))

    @staticmethod
    def _default_page(d: TaskDef) -> str | None:
        """Where an unnamed number goes: orders if the task writes it, else its first page (None: no pages)."""
        if "orders" in d.writes:
            return "orders"
        return d.writes[0] if d.writes else None

    @staticmethod
    def _name_error(name: str) -> str | None:
        """Why a number name is refused, or None if it may be used (DESIGN §5.4)."""
        if name in RESERVED_NAMES:
            return "the factory keeps for itself"
        if not re.fullmatch(NAME_RE, name):
            return "that is not allowed"
        return None

    def _derive(self, task_id: str, graph: Graph, states: dict[str, TaskState]) -> Status:
        """The status rule (DESIGN §4.1). ACTIVE is kept as is; everything else is decided here."""
        d = graph.tasks[task_id]
        st = states[task_id]
        if st.status is Status.ACTIVE:
            return Status.ACTIVE
        posted = st.result_version >= 1
        if d.kind == "outside":
            if not all(_done(states[n]) for n in d.needs):
                return Status.BLOCKED
            return Status.DONE if (posted and not st.stale) else Status.READY
        needs_on_pages = all(states[n].result_version >= 1 for n in d.needs)
        person = d.kind == "person"
        if not posted:
            if not needs_on_pages:
                return Status.BLOCKED
            return Status.PERSON if person else Status.READY
        if st.stale:
            return Status.PERSON if person else Status.READY
        return Status.DONE

    def _stash(self, order_id: str, folder: str, src: Path) -> tuple[str, str, int]:
        """Copy a file to its content-addressed place. Returns (path under runs/<order>, sha256, bytes)."""
        data = src.read_bytes()
        sha = hashlib.sha256(data).hexdigest()
        rel = f"pages/{folder}/{sha[:16]}/{src.name}"
        dest = self.runs_dir / order_id / rel
        if not (dest.is_file() and dest.stat().st_size == len(data)):
            dest.parent.mkdir(parents=True, exist_ok=True)
            # write beside the destination, then move it into place: a reader never sees a part-written file
            tmp = dest.with_name(dest.name + f".tmp-{os.getpid()}-{threading.get_ident()}")
            try:
                tmp.write_bytes(data)
                os.replace(tmp, dest)
            except BaseException:
                tmp.unlink(missing_ok=True)
                raise
        return rel, sha, len(data)

    @staticmethod
    def _inside(approach_dir: Path | None, name: str) -> Path | None:
        """A file under approach_dir, or None if it is missing or escapes the folder."""
        if approach_dir is None or not name:
            return None
        base = Path(approach_dir).resolve()
        p = (base / name).resolve()
        try:
            p.relative_to(base)
        except ValueError:
            return None
        return p if p.is_file() else None

    # ───────────────────────── orders ─────────────────────────

    def place_order(self, form: dict) -> str:
        """Create an order from the form: every task, the first pages, then refresh. Returns the order id."""
        with self._lock, self.store.transaction():
            n = self.store.next_order_number()
            oid = f"order-{n}"
            name = form.get("name") or f"Order {n}"
            settings = self.settings
            tasks = list(self.blueprint.task_list)
            self.store.create_order(oid, name, dict(form), settings.to_dict(), tasks)
            for t in tasks:
                self.store.save_state(TaskState(order_id=oid, task_id=t.id,
                                                cap_usd=settings.cap_usd, max_tries=settings.max_tries))
            self.store.put_entry(oid, "orders", "order/form", form, author="person")
            for entry in self._registry().seed_entries():
                self.store.put_entry(oid, "tools", entry["name"], entry, author="factory")
            for req in self.blueprint.req_ids():
                cited = [t.id for t in tasks if req in t.req]
                self.store.put_entry(oid, "requests", req, {"status": "planned", "tasks": cited}, author="factory")
            if not settings.autostart:
                self.store.update_order(oid, status=OrderStatus.PAUSED)
            model = form.get("model") or "the model"
            self._log(oid, "order",
                      f"Order {n} placed: {model}. Every task waits for its needs, and tasks with none are ready.")
            self.refresh(oid)
            return oid

    def set_order_status(self, order_id: str, status: str, note: str = "") -> None:
        """A person starts, pauses, resumes or parks an order."""
        with self._lock, self.store.transaction():
            order = self._order(order_id)
            if order["status"] == OrderStatus.FINISHED.value:
                raise ValueError("This order is finished. Its status cannot change.")
            try:
                new = OrderStatus(status)
            except ValueError:
                raise ValueError(f"Unknown order status {status!r}.") from None
            if new is OrderStatus.FINISHED:
                raise ValueError("An order finishes only when every task is done.")
            fields = {"status": new}
            if note:
                fields["note"] = note
            if order["status"] == OrderStatus.PARKED.value and new is OrderStatus.RUNNING:
                for st in self.store.list_states(order_id):  # a person looked at it: fresh error and council counts
                    if st.councils or st.errors:
                        st.councils = 0
                        st.errors = 0
                        self.store.save_state(st)
            self.store.update_order(order_id, **fields)
            self._mark(order_id)
            msg = f"The order is now {new.value}."
            if note:
                msg += f" {note}"
            self._log(order_id, "order", msg)

    def orders(self) -> list[dict]:
        with self._lock:
            return self.store.list_orders()

    def running_orders(self) -> list[str]:
        with self._lock:
            return [o["id"] for o in self.store.list_orders() if o["status"] == OrderStatus.RUNNING.value]

    def open_orders(self) -> list[str]:
        with self._lock:
            return [o["id"] for o in self.store.list_orders()
                    if o["status"] in (OrderStatus.RUNNING.value, OrderStatus.PAUSED.value)]

    def order_settings(self, order_id: str) -> Settings:
        with self._lock:
            return Settings.from_dict(self._order(order_id)["settings"])

    def update_settings(self, settings: Settings) -> None:
        with self._lock:
            self.settings = settings
            self.store.put_settings(settings.to_dict())
            self._cache.clear()   # settings may change lease rules: every order gets a full refresh next time

    def spent(self, order_id: str) -> float:
        """What the order has spent over all its runs (the sum of every task's spent_total_usd)."""
        with self._lock:
            return sum(st.spent_total_usd for st in self._states(order_id).values())

    # ───────────────────────── graph and reads ─────────────────────────

    def task_def(self, order_id: str, task_id: str) -> TaskDef:
        with self._lock:
            return self.graph(order_id).tasks[task_id]

    def task_defs(self, order_id: str) -> dict[str, TaskDef]:
        with self._lock:
            return dict(self.graph(order_id).tasks)

    def state(self, order_id: str, task_id: str) -> TaskState:
        with self._lock:
            return self.store.get_state(order_id, task_id)

    def graph(self, order_id: str) -> Graph:
        """The order's Graph, cached until a task is added or extra uses change."""
        with self._lock:
            g = self._graphs.get(order_id)
            if g is None:
                self._order(order_id)
                extra = {s.task_id: list(s.extra_uses) for s in self.store.list_states(order_id) if s.extra_uses}
                g = Graph(self.store.order_tasks(order_id), self.blueprint.stage_order, extra)
                self._graphs[order_id] = g
            return g

    def refresh(self, order_id: str, force: bool = False) -> None:
        """Expire loop leases, derive every status, log the unlocks, and check the finish line.

        Cheap when nothing changed: a full pass runs only if the order is dirty, has never had one, has no
        cached expiry, or its earliest lease expiry has passed. force=True always runs the full pass.
        """
        with self._lock, self.store.transaction():
            if not force and order_id in self._cache and order_id not in self._dirty:
                nxt = self._cache[order_id]
                if nxt is None or time.time() < nxt:
                    return
            self._dirty.discard(order_id)
            order = self._order(order_id)
            graph = self.graph(order_id)
            states = self._states(order_id)
            now = time.time()
            for tid in graph.tasks:
                st = states[tid]
                if (st.status is Status.ACTIVE and st.lease is not None and st.lease != FOUNDRY_LEASE
                        and st.lease_expires is not None and st.lease_expires < now):
                    loop = st.lease
                    st.lease = None
                    st.lease_expires = None
                    st.progress = None
                    st.status = Status.READY
                    st.step = Step.READY
                    st.last_outcome = "expired"
                    self.store.save_state(st)
                    self._log(order_id, "lease", f"The lease on {tid} ran out. Another loop will take it.",
                              task_id=tid, loop=loop)
            for tid in graph.tasks:
                st = states[tid]
                new = self._derive(tid, graph, states)
                if new is st.status:
                    continue
                old = st.status
                st.status = new
                st.step = _STEP_FOR[new]
                self.store.save_state(st)
                if old is Status.BLOCKED and new is Status.READY:
                    self._log(order_id, "unlock", f"{tid} is ready: everything it needs is on the pages.", task_id=tid)
                elif old is Status.BLOCKED and new is Status.PERSON:
                    self._log(order_id, "person", f"{tid} is waiting for a person.", task_id=tid)
            if order["status"] != OrderStatus.FINISHED.value and all(
                    st.result_version >= 1 and not st.stale and st.status is not Status.ACTIVE
                    for st in states.values()):
                self.store.update_order(order_id, status=OrderStatus.FINISHED, finished_at=time.time())
                self._log(order_id, "finish", self.blueprint.raw["meta"]["finished"])
            expiries = [st.lease_expires for st in states.values()
                        if st.status is Status.ACTIVE and st.lease is not None and st.lease != FOUNDRY_LEASE
                        and st.lease_expires is not None]
            self._cache[order_id] = min(expiries) if expiries else None

    def ready_list(self, order_id: str) -> list[str]:
        with self._lock:
            self.refresh(order_id)
            states = self._states(order_id)
            return [tid for tid in self.graph(order_id).rank if states[tid].status is Status.READY]

    def recover(self) -> int:
        """At start-up: give back every lease a loop held (the foundry's lease stays). Returns how many."""
        count = 0
        with self._lock:
            for oid in self.open_orders():
                with self.store.transaction():
                    for st in self._states(oid).values():
                        if st.lease is None or st.lease == FOUNDRY_LEASE:
                            continue
                        loop, tid = st.lease, st.task_id
                        self._free(st)
                        self.store.save_state(st)
                        self._log(oid, "lease", f"The factory restarted. {tid} goes back to the ready list.",
                                  task_id=tid, loop=loop)
                        count += 1
                self._mark(oid)
                self.refresh(oid)
        return count

    # ───────────────────────── claims and leases ─────────────────────────

    def claim(self, order_id: str, loop_id: str) -> str | None:
        """Give the first ready non-person task (ranked by the graph) to this loop. None if nothing or paused."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            order = self._order(order_id)
            if order["status"] != OrderStatus.RUNNING.value:
                return None
            ttl = self.order_settings(order_id).lease_ttl_s
            graph = self.graph(order_id)
            states = self._states(order_id)
            for tid in graph.rank:
                st = states[tid]
                if st.status is not Status.READY or graph.tasks[tid].kind == "person":
                    continue
                if not st.run_open:
                    st.tries = 1
                    st.run_open = True
                    st.last_outcome = None
                    cfg = self.order_settings(order_id)
                    st.spent_usd = 0.0      # cap_usd and max_tries are per run: a new run starts from the settings
                    st.cap_usd = cfg.cap_usd
                    st.max_tries = cfg.max_tries
                    st.councils = 0
                st.status = Status.ACTIVE
                st.lease = loop_id
                st.lease_expires = time.time() + ttl
                st.step = Step.CLAIM
                st.progress = 0.0
                st.restart = False
                st.claim_inputs = {dep: states[dep].result_version for dep in self._deps(graph, tid)}
                self.store.save_state(st)
                self._mark(order_id)
                self._log(order_id, "claim", f"{loop_id} took {tid} on a lease.", task_id=tid, loop=loop_id)
                return tid
            return None

    def heartbeat(self, order_id: str, task_id: str, loop_id: str, step: Step, progress: float | None = None) -> bool:
        """Extend the lease. False when the loop no longer holds the task (it must stop quietly)."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            st = self.store.get_state(order_id, task_id)
            if st.status is not Status.ACTIVE or st.lease != loop_id:
                return False
            st.lease_expires = time.time() + self.order_settings(order_id).lease_ttl_s
            st.step = step
            if progress is not None:
                st.progress = progress
            self.store.save_state(st)
            return True

    def restart_requested(self, order_id: str, task_id: str) -> bool:
        with self._lock:
            return self.store.get_state(order_id, task_id).restart

    def begin_rerun(self, order_id: str, task_id: str) -> None:
        """A loop restarts on the real numbers: clear the restart flag and read the current versions."""
        with self._lock, self.store.transaction():
            st = self.store.get_state(order_id, task_id)
            st.restart = False
            st.claim_inputs = self._current_versions(order_id, task_id)
            self.store.save_state(st)

    def release(self, order_id: str, task_id: str, loop_id: str, reason: str) -> None:
        """Give the lease back; the task goes to whatever its state says."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            self._require_lease(order_id, task_id, loop_id)
            st = self.store.get_state(order_id, task_id)
            self._free(st)
            self.store.save_state(st)
            self._mark(order_id)
            msg = f"{loop_id} let go of {task_id}."
            if reason:
                msg += f" {reason}"
            self._log(order_id, "lease", msg, task_id=task_id, loop=loop_id)
            self.refresh(order_id)

    @staticmethod
    def _free(st: TaskState) -> None:
        """Clear a task's lease and put it back on the ready list (refresh decides the final status)."""
        st.lease = None
        st.lease_expires = None
        st.progress = None
        st.status = Status.READY
        st.step = Step.READY

    def give_up(self, order_id: str, task_id: str, loop_id: str, reason: str) -> None:
        """An error the loop could not recover from (not a failed test): log it, free the lease, count it.

        Three errors in a row park the order (DESIGN §5.4). errors resets on a post or when a person resumes.
        Never raises for a lease the loop does not hold.
        """
        with self._lock, self.store.transaction():
            st = self.store.get_state(order_id, task_id)
            self._log(order_id, "error", f"{task_id} stopped on an error: {reason}", task_id=task_id, loop=loop_id)
            if st.status is Status.ACTIVE and st.lease == loop_id:
                self._free(st)
            st.errors += 1
            self.store.save_state(st)
            self._mark(order_id)
            live = self._order(order_id)["status"] in (OrderStatus.RUNNING.value, OrderStatus.PAUSED.value)
            if st.errors >= 3 and live:
                note = (f"{task_id} hit the same error 3 times: {reason}. "
                        "The order is parked until a person resumes it.")
                self.store.update_order(order_id, status=OrderStatus.PARKED, note=note)
                self._log(order_id, "error", note, task_id=task_id, loop=loop_id)
            self.refresh(order_id)

    # ───────────────────────── inputs and posts ─────────────────────────

    def inputs_for(self, order_id: str, task_id: str) -> dict:
        """The versions a task stands on, and the readable entries on its pages (DESIGN §4.4)."""
        with self._lock:
            graph = self.graph(order_id)
            d = graph.tasks[task_id]
            states = self._states(order_id)
            deps = self._deps(graph, task_id)
            versions = {dep: states[dep].result_version for dep in deps}
            guessed = [u for u in graph.uses_of(task_id) if states[u].result_version < 1]
            entries: list[Entry] = []
            seen: set[tuple] = set()

            def add(items) -> None:
                for e in items:
                    k = (e.page, e.key, e.version)
                    if k not in seen:
                        seen.add(k)
                        entries.append(e)

            form = self.store.latest(order_id, "orders", "order/form")
            if form is not None:
                add([form])
            for page in dict.fromkeys(["orders", *d.reads]):
                for dep in deps:
                    add(self.store.entries(order_id, page, author=dep))
            for dep in deps:                    # a dependency's result: its summary and files, from its home page
                home = self._default_page(graph.tasks[dep])
                for name in ("summary", "artifacts"):
                    e = self.store.latest(order_id, home, f"{dep}/{name}") if home else None
                    if e is not None:
                        add([e])
            if "library" in d.reads:
                add(self.store.entries(order_id, "library"))
            if "requests" in d.reads:
                add(self.store.entries(order_id, "requests"))
            add(self.store.entries(order_id, "journal", author=task_id))
            add(self.store.entries(order_id, "tests", prefix=f"{task_id}/"))
            return {"versions": versions, "entries": entries, "guessed": guessed}

    def _provenance(self, order_id: str, task_id: str) -> list[dict]:
        return [{"page": e.page, "key": e.key, "version": e.version}
                for e in self.inputs_for(order_id, task_id)["entries"]]

    def post(self, order_id: str, task_id: str, loop_id: str, attempt_id: int | None, answer: dict,
             used_versions: dict, approach_dir: Path | None) -> None:
        """Write a maker's answer to the pages, move the task to DONE, and reach its dependents (DESIGN §4.5).

        Files are hashed and copied before the engine lock is taken (the copies are content-addressed, so an
        unused copy is harmless). The lease is checked again under the lock, before anything is written.
        """
        d = self.task_def(order_id, task_id)
        stashed = self._stash_answer(order_id, d, answer, approach_dir)
        with self._lock:
            self.refresh(order_id)
            self._require_lease(order_id, task_id, loop_id)
            with self.store.transaction():
                prov = self._provenance(order_id, task_id)
                changed = self._write_answer(order_id, d, answer, attempt_id, prov, stashed)
                if self.store.get_state(order_id, task_id).result_version == 0:
                    changed = True
                graph = self.graph(order_id)
                oracles = ", ".join(d.oracle) or "no oracle"
                self._land(order_id, task_id, used_versions, changed, "pass",
                           f"{task_id} passed its test ({oracles}).", loop=loop_id,
                           data={"to": graph.dependents(task_id)})

    def _stash_answer(self, order_id: str, d: TaskDef, answer: dict, approach_dir: Path | None) -> dict:
        """Hash and copy the answer's files. Runs without the engine lock.

        Keys: ("artifact", name) and ("tool", name). A value is (path under runs/<order>, sha256, bytes), or None
        when the file is missing or lies outside the approach folder. Only what the task may write is copied.
        """
        out: dict = {}
        if self._default_page(d) is not None:
            for name in answer.get("artifacts") or []:
                src = self._inside(approach_dir, name)
                out[("artifact", name)] = self._stash(order_id, d.id, src) if src is not None else None
        if "tools" in d.writes:
            for t in answer.get("tools") or []:
                name = t.get("name", "")
                if name not in d.tools:
                    continue
                src = self._inside(approach_dir, t.get("file", ""))
                out[("tool", name)] = self._stash(order_id, f"tools/{name}", src) if src is not None else None
        return out

    def _refuse_page(self, order_id: str, task_id: str, page: str) -> None:
        self._log(order_id, "error",
                  f"{task_id} tried to write to the {page} page, which it does not own. The write was refused.",
                  task_id=task_id)

    def _write_answer(self, order_id: str, d: TaskDef, answer: dict, attempt_id: int | None,
                      prov: list[dict], stashed: dict) -> bool:
        """Write numbers, summary, artifacts, library, requests, tools and journal. True if a changing entry moved."""
        tid = d.id
        writes = set(d.writes)
        default = self._default_page(d)
        changed = False
        numbers = answer.get("numbers") or []
        if numbers and default is None:
            self._log(order_id, "error",
                      f"{tid} has no page it may write to, so its numbers were refused.", task_id=tid)
            numbers = []
        for n in numbers:
            name = n.get("name") if isinstance(n.get("name"), str) else ""
            why = self._name_error(name)
            if why is not None:
                self._log(order_id, "error", f"{tid} used a number name {why}: {name}.", task_id=tid)
                continue
            page = n.get("page") or default
            if page not in writes:
                self._refuse_page(order_id, tid, page)
                continue
            _, wrote = self.store.put_entry(order_id, page, f"{tid}/{name}", n.get("value"), author=tid,
                                            rung=n.get("rung") or d.rung, unit=n.get("unit"),
                                            attempt_id=attempt_id, inputs=prov)
            changed = changed or wrote
        home = self._default_page(d)      # summary and artifacts live on the task's home page (DESIGN §5.4)
        if home is not None:
            _, wrote = self.store.put_entry(order_id, home, f"{tid}/summary", answer.get("summary", ""),
                                            author=tid, attempt_id=attempt_id, inputs=prov)
            changed = changed or wrote
        arts = answer.get("artifacts") or []
        if arts and home is None:
            self._log(order_id, "error", f"{tid} writes no page, so its files were not kept.", task_id=tid)
        elif arts:
            files = []
            for name in arts:
                info = stashed.get(("artifact", name))
                if info is None:
                    self._log(order_id, "error",
                              f"{tid} listed {name}, which is missing or outside its folder. It was skipped.",
                              task_id=tid)
                    continue
                rel, sha, size = info
                files.append({"name": name, "path": rel, "sha256": sha, "bytes": size})
            if files:
                _, wrote = self.store.put_entry(order_id, home, f"{tid}/artifacts", {"files": files},
                                                author=tid, attempt_id=attempt_id, inputs=prov)
                changed = changed or wrote
        for lib in answer.get("library") or []:
            if "library" not in writes:
                self._refuse_page(order_id, tid, "library")
                continue
            value = {"description": lib.get("description", ""), "files": lib.get("files") or [],
                     "task": tid, "rung": d.rung}
            _, wrote = self.store.put_entry(order_id, "library", lib["name"], value, author=tid, rung=d.rung,
                                            attempt_id=attempt_id, inputs=prov)
            changed = changed or wrote
        for r in answer.get("requests") or []:
            self.open_request(order_id, tid, r["kind"], r["title"], r["detail"])
        for t in answer.get("tools") or []:
            self._accept_tool(order_id, d, t, attempt_id, stashed)
        for j in answer.get("journal") or []:
            self._journal(order_id, tid, j.get("finding", ""), "finding", rerun=j.get("rerun"))
        return changed

    def _accept_tool(self, order_id: str, d: TaskDef, t: dict, attempt_id: int | None, stashed: dict) -> None:
        """A tool a task built or changed: accepted only if the tools rules allow it (DESIGN §7.2)."""
        name = t.get("name", "")
        allowed = name in d.tools and "tools" in d.writes and self._registry().may_change(d, name)
        if not allowed:
            if self.blueprint.is_ruler(name):
                msg = f"{d.id} tried to change the ruler {name}. Rulers change only by council vote."
            else:
                msg = f"{d.id} may not change {name}."
            self._log(order_id, "error", msg, task_id=d.id)
            return
        info = stashed.get(("tool", name))
        if info is None:
            self._log(order_id, "error",
                      f"{d.id} listed {t.get('file', '')} for {name}, which is missing or outside its folder. "
                      "It was skipped.", task_id=d.id)
            return
        rel, sha, _ = info
        prev = self.store.latest(order_id, "tools", name)
        if prev is not None and isinstance(prev.value, dict) and "ruler" in prev.value:
            ruler = prev.value["ruler"]
        else:
            ruler = self.blueprint.is_ruler(name)
        value = {"name": name, "description": t.get("description", ""), "ruler": ruler,
                 "builders": self.blueprint.tool_builders(name), "status": "ready", "path": rel, "sha256": sha}
        self.store.put_entry(order_id, "tools", name, value, author=d.id, attempt_id=attempt_id)

    def _land(self, order_id: str, task_id: str, used: dict, changed: bool, kind: str, message: str,
              loop: str | None = None, data: dict | None = None) -> None:
        """Shared bookkeeping for post, sign and foundry accept: version, inputs, DONE, propagate, refresh."""
        st = self.store.get_state(order_id, task_id)
        if changed:
            st.result_version += 1
        st.lease = None
        st.lease_expires = None
        st.progress = None
        st.status = Status.READY   # placeholder: refresh derives DONE (or READY/PERSON if stale)
        st.step = Step.READY
        st.run_open = False
        st.last_outcome = "pass"
        st.restart = False
        st.approach_hint = None    # the council's hint was for the try that is now posted
        st.errors = 0
        st.inputs = {k: int(v) for k, v in dict(used).items()}
        current = self._current_versions(order_id, task_id)
        st.stale = any(st.inputs.get(dep, 0) != v for dep, v in current.items())
        self.store.save_state(st)
        self._mark(order_id)
        self._log(order_id, kind, message, task_id=task_id, loop=loop, data=data)
        if changed:
            self._propagate(order_id, task_id)
        self.refresh(order_id)

    def _propagate(self, order_id: str, task_id: str) -> None:
        """A number moved: running dependents restart, posted dependents go stale (DESIGN §4.6)."""
        graph = self.graph(order_id)
        new_v = self.store.get_state(order_id, task_id).result_version
        for dep_id in graph.dependents(task_id):
            ds = self.store.get_state(order_id, dep_id)
            if ds.status is Status.ACTIVE:
                if ds.claim_inputs.get(task_id, 0) < new_v:
                    ds.restart = True
                    self.store.save_state(ds)
                    self._log(order_id, "stale", f"{task_id} landed. {dep_id} reruns on the real numbers.",
                              task_id=dep_id)
            elif ds.result_version >= 1 and not ds.stale and ds.inputs.get(task_id, 0) < new_v:
                ds.stale = True
                self.store.save_state(ds)
                if graph.tasks[dep_id].kind == "person":
                    msg = f"{task_id} moved. {dep_id} needs its signature again."
                else:
                    msg = f"{task_id} moved. {dep_id} reruns on the real numbers."
                self._log(order_id, "stale", msg, task_id=dep_id)

    # ───────────────────────── failures, spend, council ─────────────────────────

    def add_spend(self, order_id: str, task_id: str, usd: float, counts_to_cap: bool = True) -> None:
        """Add a call's cost to the task's spend. Needs no lease: council and checker calls can finish after a release.

        counts_to_cap False (council calls): the cost goes into the task's and the order's totals but not into this
        run's spend, so a council can never use up the budget it just granted (DESIGN §5.4).
        """
        with self._lock, self.store.transaction():
            st = self.store.get_state(order_id, task_id)
            if counts_to_cap:
                st.spent_usd += float(usd or 0.0)
            st.spent_total_usd += float(usd or 0.0)
            self.store.save_state(st)

    def foundry_attempts(self, order_id: str) -> int:
        """How many foundry submissions this order has had so far (attempts with role 'foundry')."""
        with self._lock:
            return sum(1 for a in self.store.attempts(order_id) if a.role == "foundry")

    def fail_try(self, order_id: str, task_id: str, loop_id: str, case: str, attempt_id: int | None,
                 kind: str = "case") -> str:
        """A try failed. kind 'case' (a failed test): journal the case and make it a tests case entry.
        kind 'finding' (the checker could not write a runnable test): journal a finding only, no tests entry.
        Either way the try counts. Returns 'retry' or 'council'."""
        if kind not in ("case", "finding"):
            raise ValueError(f"Unknown failure kind {kind!r}.")
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            self._require_lease(order_id, task_id, loop_id)
            st = self.store.get_state(order_id, task_id)
            n = st.tries
            self._journal(order_id, task_id, case, kind)
            if kind == "case":
                self.store.put_entry(order_id, "tests", f"{task_id}/case/{n}", {"case": case, "try": n},
                                     author="factory", attempt_id=attempt_id)
                msg = (f"{task_id} failed its test on try {n}. "
                       "The case that broke it goes to the journal and becomes a test.")
            else:
                msg = f"{task_id} failed on try {n}. The finding goes to the journal."
            self._log(order_id, "fail", msg, task_id=task_id, loop=loop_id, data={"try": n})
            st.tries = n + 1
            st.last_outcome = "fail"
            council = st.tries > st.max_tries or st.spent_usd >= st.cap_usd
            st.step = Step.COUNCIL if council else Step.JOURNAL
            self.store.save_state(st)
            self._mark(order_id)
            return "council" if council else "retry"

    def apply_council(self, order_id: str, task_id: str, decision: dict) -> None:
        """Apply the council's choice: more budget, another approach, the fallback, or park; reopen what it lists.

        choice None means the council had no quorum (DESIGN §5.0): the order is parked with the argument as its note.
        """
        choice = decision.get("choice")
        no_quorum = choice is None
        if not no_quorum and choice not in COUNCIL_CAP_OPTIONS:
            raise ValueError(f"Unknown council choice {choice!r}.")
        argument = str(decision.get("argument") or "")
        if no_quorum and not argument:
            argument = _NO_QUORUM
        reopen = list(decision.get("reopen") or [])
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            graph = self.graph(order_id)
            known = []
            for r in reopen:
                if r in graph.tasks:
                    known.append(r)
                else:
                    self._journal(order_id, task_id,
                                  f"The council asked to reopen {r}, which is not a task of this order.", "finding")
            reopen = known
            st = self.store.get_state(order_id, task_id)
            st.councils += 1
            if choice == "more budget":
                st.cap_usd *= 2
                st.max_tries += 2
            elif choice in ("another approach", "the fallback"):
                st.max_tries += 2
                st.approach_hint = argument
            self.store.save_state(st)
            self.store.add_council(order_id, task_id, {"choice": choice, "argument": argument, "reopen": reopen})
            self._mark(order_id)
            if no_quorum:
                self._journal(order_id, task_id, argument, "council")
                self._log(order_id, "council",
                          f"The council could not reach a quorum on {task_id}. "
                          "The order is parked until a person resumes it.",
                          task_id=task_id, data={"choice": None, "argument": argument})
            else:
                self._journal(order_id, task_id, f"Council chose {choice}. {argument}".strip(), "council")
                self._log(order_id, "council", f"The council chose {choice} for {task_id}.", task_id=task_id,
                          data={"choice": choice, "argument": argument})
            for r in reopen:
                rs = self.store.get_state(order_id, r)
                if rs.result_version >= 1 and not rs.stale:
                    rs.stale = True
                    self.store.save_state(rs)
                    self._log(order_id, "council", f"The council reopened {r}. It reruns on the real numbers.",
                              task_id=r)
            if no_quorum or choice == "park the order":
                self.store.update_order(order_id, status=OrderStatus.PARKED, note=argument)
                st = self.store.get_state(order_id, task_id)
                if st.status is Status.ACTIVE:
                    st.lease = None
                    st.lease_expires = None
                    st.progress = None
                    st.status = Status.READY
                    st.step = Step.READY
                    self.store.save_state(st)
                if not no_quorum:
                    self._log(order_id, "council", f"The council parked the order. {argument}".strip())
            self.refresh(order_id)

    # ───────────────────────── requests become lab tasks ─────────────────────────

    def open_request(self, order_id: str, from_task: str, kind: str, title: str, detail: str) -> str:
        """Turn a request into a dynamic lab task (DESIGN §4.8). Returns the request key, e.g. 'Q-24'."""
        with self._lock, self.store.transaction():
            graph = self.graph(order_id)
            requester = graph.tasks[from_task]
            title_key = title.strip().lower()
            existing = self.store.entries(order_id, "requests")
            for e in existing:
                if isinstance(e.value, dict) and str(e.value.get("title", "")).strip().lower() == title_key:
                    return e.key
            nums = [int(m.group(1)) for e in existing if (m := re.match(r"^Q-(\d+)$", e.key))]
            nums += [int(r[2:]) for r in self.blueprint.req_ids()]
            nn = max(nums, default=0) + 1
            key = f"Q-{nn:02d}"
            lab_id = f"lab-q{nn}"
            is_lab = requester.kind == "lab"
            value = {"kind": kind, "title": title, "detail": detail, "from_task": from_task,
                     "status": "noted" if is_lab else "open", "lab_task": None if is_lab else lab_id}
            self.store.put_entry(order_id, "requests", key, value, author=from_task)
            if is_lab:
                self._log(order_id, "request", f"{from_task} asked for {title}. It is noted on the requests page.",
                          task_id=from_task, data={"request": key})
                return key
            lab = TaskDef(
                id=lab_id,
                name=f"Lab: {title}",
                stage=requester.stage,
                lane=requester.lane,
                flow=requester.flow,
                kind="lab",
                needs=("sign-access",) if "sign-access" in graph.tasks else (),
                uses=("pick-process",) if "pick-process" in graph.tasks else (),
                rung="spice" if kind == "block" else requester.rung,
                oracle=("inside a band", "judgment"),
                makes=detail,
                test=f"A checker from another model family confirms the {kind} does what the request asks: {detail}",
                reads=("requests", "journal", "library", "tools"),
                writes=("library", "journal") + (("tools",) if kind == "tool" else ()),
                req=(key,),
                dynamic=True,
            )
            self.store.add_order_task(order_id, lab)
            settings = self.order_settings(order_id)
            self.store.save_state(TaskState(order_id=order_id, task_id=lab_id,
                                           cap_usd=settings.cap_usd, max_tries=settings.max_tries))
            rs = self.store.get_state(order_id, from_task)
            if lab_id not in rs.extra_uses:
                rs.extra_uses.append(lab_id)
                self.store.save_state(rs)
            self._graphs.pop(order_id, None)
            self._mark(order_id)
            self._log(order_id, "request", f"{from_task} asked for {title}. It becomes {lab_id}.",
                      task_id=from_task, data={"request": key, "lab": lab_id})
            self.refresh(order_id)
            return key

    def _journal(self, order_id: str, task_id: str, text: str, kind: str = "finding",
                 rerun: str | None = None) -> Entry:
        """One journal entry per text: the same text merges and counts up (DESIGN §3.1)."""
        digest = hashlib.sha1(f"{kind}\n{text}".encode("utf-8")).hexdigest()[:10]
        key = f"{task_id}/{digest}"
        prev = self.store.latest(order_id, "journal", key)
        count = (prev.value.get("count", 1) + 1) if prev is not None else 1
        st = self.store.get_state(order_id, task_id)
        value = {"text": text, "kind": kind, "count": count, "try": st.tries}
        if rerun:
            value["rerun"] = rerun
        entry, _ = self.store.put_entry(order_id, "journal", key, value, author=task_id)
        return entry

    def journal(self, order_id: str, task_id: str, text: str, kind: str = "finding") -> Entry:
        with self._lock, self.store.transaction():
            return self._journal(order_id, task_id, text, kind)

    def log(self, order_id: str, kind: str, message: str, task_id: str | None = None,
            loop: str | None = None, data: dict | None = None) -> int:
        with self._lock:
            return self._log(order_id, kind, message, task_id=task_id, loop=loop, data=data)

    # ───────────────────────── people ─────────────────────────

    def sign(self, order_id: str, task_id: str, signer: str, note: str = "") -> None:
        """A person signs a person task, once its inputs are done (DESIGN §4.9)."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            graph = self.graph(order_id)
            d = graph.tasks[task_id]
            st = self.store.get_state(order_id, task_id)
            if d.kind != "person":
                raise ValueError(f"{task_id} is not a person task. Only a person signs.")
            if st.status is not Status.PERSON:
                raise ValueError(f"{task_id} is not waiting for a signature.")
            states = self._states(order_id)
            for n in d.needs:
                if not _done(states[n]):
                    raise ValueError(f"{n} is rerunning. Sign once it posts again.")
            covers = self._current_versions(order_id, task_id)
            prev = self.store.latest(order_id, "orders", f"{task_id}/signature")
            prev_v = prev.value if prev is not None and isinstance(prev.value, dict) else {}
            same = (prev is not None and prev_v.get("covers") == covers and prev_v.get("signer") == signer)
            self.store.put_entry(order_id, "orders", f"{task_id}/signature",
                                 {"signer": signer, "note": note, "signed_at": time.time(), "covers": covers},
                                 author="person")
            # the signature entry is always stored; dependents are reached only if what is signed changed
            changed = (not same) or st.result_version == 0
            self._land(order_id, task_id, covers, changed, "sign",
                       _SIGN_MSG.get(task_id, f"{task_id} was signed by a person."))

    # ───────────────────────── outside (the foundry) ─────────────────────────

    def foundry_wait(self, order_id: str, task_id: str, loop_id: str) -> None:
        """The files went to the foundry. The lease becomes the foundry's: no expiry, the loop is free."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            self._require_lease(order_id, task_id, loop_id)
            st = self.store.get_state(order_id, task_id)
            st.lease = FOUNDRY_LEASE
            st.lease_expires = None
            st.step = Step.FOUNDRY
            st.progress = None
            self.store.save_state(st)
            self._mark(order_id)
            self._log(order_id, "foundry", f"The files for {task_id} went to the foundry. The loop is free.",
                      task_id=task_id, loop=loop_id)
            self.refresh(order_id)

    def _close_foundry_attempt(self, order_id: str, accepted: bool, report: str) -> None:
        """Finish the order's latest still-running foundry attempt: outcome pass or fail, summary = first line."""
        running = [a for a in self.store.attempts(order_id) if a.role == "foundry" and a.outcome == "running"]
        if not running or running[-1].id is None:
            return
        a = running[-1]
        lines = report.strip().splitlines()
        self.store.finish_attempt(a.id, "pass" if accepted else "fail", a.cost_usd, lines[0] if lines else "")

    def foundry_result(self, order_id: str, task_id: str, accepted: bool, report: str) -> None:
        """The foundry's answer. Accepted posts; rejected reopens finish-gdsii and the outside task's needs."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            st = self.store.get_state(order_id, task_id)
            if st.status is not Status.ACTIVE or st.lease != FOUNDRY_LEASE:
                raise ValueError(f"{task_id} is not at the foundry.")
            graph = self.graph(order_id)
            self._close_foundry_attempt(order_id, accepted, report)
            self._mark(order_id)
            if accepted:
                _, wrote = self.store.put_entry(order_id, "orders", f"{task_id}/accepted",
                                                {"accepted": True, "report": report}, author=task_id,
                                                inputs=self._provenance(order_id, task_id))
                changed = wrote or st.result_version == 0
                self._land(order_id, task_id, st.claim_inputs, changed, "foundry",
                           "The foundry accepted the files.")
                return
            st.lease = None
            st.lease_expires = None
            st.progress = None
            st.status = Status.READY
            st.step = Step.READY
            st.run_open = False
            st.last_outcome = "fail"
            self.store.save_state(st)
            self._journal(order_id, task_id, report, "case")
            n = len(self.store.entries(order_id, "tests", prefix="finish-gdsii/case/")) + 1
            self.store.put_entry(order_id, "tests", f"finish-gdsii/case/{n}", {"case": report, "from": task_id},
                                 author="factory")
            fg = self.store.get_state(order_id, "finish-gdsii")
            fg.stale = True
            self.store.save_state(fg)
            for need in graph.tasks[task_id].needs:
                ns = self.store.get_state(order_id, need)
                ns.stale = True
                self.store.save_state(ns)
            self._log(order_id, "foundry",
                      "The foundry rejected the files. finish-gdsii reopens with the foundry's report as a new test.",
                      task_id=task_id)
            self.refresh(order_id)

    # ───────────────────────── for the UI ─────────────────────────

    def snapshot(self, order_id: str, after_event: int = 0) -> dict:
        """What the dashboard draws (DESIGN §4.11)."""
        with self._lock:
            self.refresh(order_id)
            order = self._order(order_id)
            graph = self.graph(order_id)
            states = self._states(order_id)
            counts = {k: 0 for k in ("done", "active", "ready", "blocked", "person")}
            tasks: dict[str, dict] = {}
            waiting: list[dict] = []
            for tid, d in graph.tasks.items():
                st = states[tid]
                counts[_COUNT_KEY[st.status]] += 1
                tasks[tid] = {
                    "status": st.status.value,
                    "step": st.step.value,
                    "tries": st.tries,
                    "progress": st.progress,
                    "lease": st.lease,
                    "stale": st.stale,
                    "restart": st.restart,
                    "result_version": st.result_version,
                    "spent_usd": st.spent_usd,
                    "spent_total_usd": st.spent_total_usd,
                    "cap_usd": st.cap_usd,
                    "last_outcome": st.last_outcome,
                    "failed": st.last_outcome == "fail",
                    "dynamic": d.dynamic,
                    "note": st.note,
                }
                if st.status is Status.PERSON:
                    waiting.append({"task": tid, "kind": "sign", "label": d.sign or "Sign"})
                elif st.status is Status.ACTIVE and st.lease == FOUNDRY_LEASE:
                    waiting.append({"task": tid, "kind": "foundry", "label": "Record the foundry's answer"})
            ready = [tid for tid in graph.rank if states[tid].status is Status.READY]
            leases = [{"loop": st.lease, "task": tid, "step": st.step.value, "progress": st.progress,
                       "since": st.updated_at}
                      for tid, st in states.items() if st.status is Status.ACTIVE and st.lease]
            events = [asdict(e) for e in self.store.events(order_id, after_id=after_event, limit=200)]
            return {
                "order": {"id": order["id"], "name": order["name"], "status": order["status"],
                          "note": order["note"], "created_at": order["created_at"],
                          "finished_at": order["finished_at"], "form": order["form"]},
                "counts": counts,
                "tasks": tasks,
                "ready": ready,
                "leases": leases,
                "waiting": waiting,
                "events": events,
                "last_event": self.store.last_event_id(order_id),
                "spent_usd": sum(st.spent_total_usd for st in states.values()),
                "p5_ok": Settings.from_dict(order["settings"]).p5_ok(),
                "finished": order["status"] == OrderStatus.FINISHED.value,
                "running": order["status"] == OrderStatus.RUNNING.value,
            }

    def order_spec(self, order_id: str) -> dict:
        """The blueprint JSON with the order's own task list, each task carrying state, tries, progress, lease."""
        with self._lock:
            self.refresh(order_id)
            graph = self.graph(order_id)
            states = self._states(order_id)
            spec = copy.deepcopy(self.blueprint.raw)
            raw_by_id = {t["id"]: t for t in spec["tasks"]}
            out = []
            for tid, d in graph.tasks.items():
                st = states[tid]
                base = dict(raw_by_id.get(tid) or d.to_dict())
                active = st.status is Status.ACTIVE
                base.update({
                    "state": st.status.value,
                    "tries": st.tries,
                    "progress": st.progress if active else None,
                    "lease": st.lease if active else None,
                    "dynamic": d.dynamic,
                })
                out.append(base)
            spec["tasks"] = out
            return spec
