"""The work graph engine (DESIGN.md §4): statuses, leases, posts, staleness, signatures, requests, the finish line.

Every public method holds `self._lock`. Writes that belong together run inside `store.transaction()`.
Statuses are only decided by `_derive` (via `refresh`); nothing else sets READY/BLOCKED/DONE/PERSON.
"""
from __future__ import annotations

import copy
import hashlib
import json
import math
import os
import random
import re
import secrets
import shutil
import statistics
import threading
import time
from dataclasses import asdict, replace
from pathlib import Path

from factory.blueprint import Blueprint, Graph
from factory.contracts import (
    COUNCIL_CAP_OPTIONS,
    FOUNDRY_LEASE,
    NAME_RE,
    PAGES,
    RESERVED_NAMES,
    RUNGS,
    Attempt,
    Entry,
    Event,
    OrderStatus,
    Settings,
    Status,
    Step,
    TaskDef,
    TaskState,
)
from factory.foundry import LAYOUT_SUFFIXES
from factory.store import Store


class LeaseLost(Exception):
    """The loop no longer holds the task's lease (it ran out, or the task went to another loop)."""


_SIGN_MSG = {
    "sign-access": "sign-access was signed by a person. The process kits and tool licences arrive.",
    "sign-tapeout": "sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked.",
}
_NO_QUORUM = "The council could not reach a quorum."
_HOLD_FIRST_S = 60.0          # a hold with no known retry time: first wait, then doubling
_HOLD_MAX_S = 900.0
# A task may have this many lab tasks from its requests. Real agents ask again in other words each time they run, and
# each lab task that lands makes the task run again, so without a limit the work never ends.
LABS_PER_TASK = 4
# The tools a lab task gets by the kind of its request. A tool or a test gets none.
_LAB_TOOLS = {"block": ("spice-optimize", "run-corners"), "answer": ("search-papers",)}
_SEAL_MAX_BYTES = 20 * 1024 * 1024
SEALED_COPY = "sealed"        # marks a stashed artifact that held a hidden item
SEALED_MIN_CHARS = 20         # shorter texts are too common to say where they came from
_NEVER_MOVES = frozenset({"summary", "notes", "open", "case", "decision", "bands"})   # stored, never a move (DESIGN 5.5 D)
RUNG_CHAIN = ("guess", "model", "spice", "layout")   # a number's rung can only go up this chain (DESIGN 5.5 Library)
TOOL_REDO = "tool version changes"     # a task whose redo says so runs again when a tool or the process kit changes
MACHINE_KEY = "machine/versions"       # on the tools page, but not a tool: what this computer runs (DESIGN 7.4)
BAND_CHECK_LIMIT = 3                   # a measured estimate may reopen its task this often per order, then a finding
_SHOW_MAX = 60                         # a value in a message is cut to this many characters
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


def _title_key(title: str) -> str:
    """Titles that differ only in capitals, spaces or punctuation are the same request. Keeps letters and digits."""
    return "".join(ch for ch in title.lower() if ch.isalnum())


def _request_number(key: str) -> int:
    """The number in a request key: Q-24 is 24. Requests are numbered in the order they were made."""
    return int(key[2:])


def _done(st: TaskState) -> bool:
    """DONE for an input: posted, not stale, not active."""
    return st.result_version >= 1 and not st.stale and st.status is not Status.ACTIVE


def sealed_texts(item) -> set[str]:
    """The texts by which a sealed item can be recognised: every string in it of SEALED_MIN_CHARS or more."""
    if isinstance(item, str):
        text = item.strip()
        return {text} if len(text) >= SEALED_MIN_CHARS else set()
    parts = item.values() if isinstance(item, dict) else item if isinstance(item, list) else ()
    return {t for part in parts for t in sealed_texts(part)}


def byte_forms(text: str) -> set[bytes]:
    """How a text can stand in a file: as plain UTF-8, or as JSON writes it (escaped)."""
    return {text.encode("utf-8"), json.dumps(text)[1:-1].encode("ascii"),
            json.dumps(text, ensure_ascii=False)[1:-1].encode("utf-8")}


def holds_sealed(data: bytes, texts: set[str]) -> bool:
    """True when the bytes hold one of the texts in any of its byte forms."""
    return any(form in data for t in texts for form in byte_forms(t))


def _order_number(order_id: str) -> int:
    """The number in an order id: order-3 is 3."""
    return int(order_id.rsplit("-", 1)[1])


def _flat(d: dict, prefix: str = "") -> dict:
    """A form as one level of keys: {"targets": {"tokens_per_s": 1}} becomes {"targets.tokens_per_s": 1}."""
    out: dict = {}
    for k, v in d.items():
        if isinstance(v, dict) and v:
            out.update(_flat(v, f"{prefix}{k}."))
        else:
            out[f"{prefix}{k}"] = v
    return out


def _changed_fields(old: dict | None, new: dict | None) -> list[tuple[str, object, object]]:
    """The fields that differ between two forms, sorted: (name, old value, new value). A missing field is None."""
    fo, fn = _flat(old or {}), _flat(new or {})
    return [(k, fo.get(k), fn.get(k)) for k in sorted(set(fo) | set(fn)) if fo.get(k) != fn.get(k)]


def _show(value) -> str:
    """A value as a message shows it: none for nothing, cut to _SHOW_MAX characters."""
    if value is None:
        return "none"
    if isinstance(value, bool):
        text = "true" if value else "false"
    elif isinstance(value, str):
        text = value
    else:
        text = json.dumps(value, sort_keys=True)
    return text if len(text) <= _SHOW_MAX else text[:_SHOW_MAX - 1] + "…"


def _runs_again(names: list[str]) -> str:
    """'flow-check runs again.' for one task, 'a and b run again.' for two or more."""
    if len(names) == 1:
        return f"{names[0]} runs again."
    return f"{', '.join(names[:-1])} and {names[-1]} run again."


def _joined(parts: list[str]) -> str:
    """'a', 'a and b', 'a, b and c'."""
    return parts[0] if len(parts) == 1 else f"{', '.join(parts[:-1])} and {parts[-1]}"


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
        # hold state (DESIGN 5.5 E), in memory: per order {"until": unix time, "reason", "step": seconds or None}
        self._holds: dict[str, dict] = {}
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
        """Why a number's or a library block's name is refused, or None if it may be used (DESIGN §5.4, §5.5 X)."""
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
        current = st.result_version >= 1 and not st.stale
        if d.kind == "person" and current:
            return Status.DONE
        if d.kind in ("person", "outside"):      # neither can be taken back: both wait until all before them holds still
            if self._moving(graph, states, task_id):
                return Status.BLOCKED
            return Status.PERSON if d.kind == "person" else Status.DONE if current else Status.READY
        if current:
            return Status.DONE
        if st.result_version == 0 and not all(states[n].result_version >= 1 for n in d.needs):
            return Status.BLOCKED
        return Status.READY

    @staticmethod
    def _moving(graph: Graph, states: dict[str, TaskState], task_id: str) -> list[str]:
        """The tasks upstream that have not posted yet, or are being redone (DESIGN §5.5 T)."""
        return [n for n in graph.before(task_id) if not _done(states[n])]

    def holds_still(self, order_id: str, task_id: str) -> bool:
        """True when nothing upstream of the task is changing. Asked right before files go to the foundry."""
        with self._lock:
            self.refresh(order_id)
            states = self._states(order_id)
            return not states[task_id].restart and not self._moving(self.graph(order_id), states, task_id)

    def _stash(self, order_id: str, folder: str, src: Path) -> tuple[str, str, int]:
        """Copy a file to its content-addressed place. Returns (path under runs/<order>, sha256, bytes)."""
        return self._stash_bytes(order_id, folder, src.name, src.read_bytes())

    def _stash_bytes(self, order_id: str, folder: str, name: str, data: bytes) -> tuple[str, str, int]:
        """Write bytes to their content-addressed place under runs/<order>. Returns (path, sha256, bytes)."""
        sha = hashlib.sha256(data).hexdigest()
        rel = f"pages/{folder}/{sha[:16]}/{name}"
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
            self._inherit(oid)
            self.refresh(oid)
            return oid

    def _inherit(self, oid: str) -> None:
        """Copy the factory's own pages from earlier orders of the same sort: library, tools and journal (DESIGN 4.9).

        Oldest first, so the newest copy wins. Tests, requests, decisions and tripwires never come along, and nothing
        that holds a hidden item or a sealed item does. A file is copied only when its sha256 still matches.
        """
        n = _order_number(oid)
        live = self.order_settings(oid).live()
        earlier = sorted((o for o in self.store.list_orders()
                          if _order_number(o["id"]) < n and Settings.from_dict(o["settings"]).live() == live),
                         key=lambda o: _order_number(o["id"]))
        blueprint_ids = {t.id for t in self.blueprint.task_list}
        copied: dict[str, set[str]] = {"library": set(), "tools": set(), "journal": set()}
        for old in earlier:
            src = old["id"]
            origin = {"order": src, "name": old["name"], "process": (old["form"] or {}).get("process_candidates")}
            hidden = {t for item_set in self.sealed_items(src) for item in item_set["items"]
                      for t in sealed_texts(item)}
            for e in self.store.entries(src, "library"):
                if "/" in e.key:          # a lab task's own numbers and summary: only a block's name has no slash
                    continue
                files = e.value.get("files") or []
                if not self._portable(src, files, hidden, e.value):
                    continue
                self._copy_files(src, order_id=oid, files=files)
                value = {**e.value, "from": e.value.get("from") or origin}
                self.store.put_entry(oid, "library", e.key, value, author="factory", rung=e.rung, unit=e.unit)
                copied["library"].add(e.key)
            for e in self.store.entries(src, "tools"):
                v = e.value
                path = str(v.get("path") or "") if isinstance(v, dict) else ""
                if not isinstance(v, dict) or v.get("status") != "ready" or not path.startswith("pages/"):
                    continue
                files = [{"path": v["path"], "sha256": v.get("sha256")}]
                if not self._portable(src, files, hidden, v):
                    continue
                self._copy_files(src, order_id=oid, files=files)
                self.store.put_entry(oid, "tools", e.key, {**v, "from": v.get("from") or origin},
                                     author="factory")
                copied["tools"].add(e.key)
                if e.key not in self.blueprint.tool_names():     # a tool the blueprint lacks joins its old users
                    self._join_tasks(src, oid, e.key)
            for e in self.store.entries(src, "journal"):
                v = e.value
                if (not isinstance(v, dict) or v.get("kind") not in ("case", "finding")
                        or holds_sealed(json.dumps(v).encode("utf-8"), hidden)):
                    continue
                author = e.author if e.author in blueprint_ids else "factory"
                self.store.put_entry(oid, "journal", e.key, {**v, "from": v.get("from") or origin}, author=author)
                copied["journal"].add(e.key)
        parts = []
        for key, one, many in (("library", "library block", "library blocks"), ("tools", "tool", "tools"),
                               ("journal", "journal entry", "journal entries")):
            if copied[key]:
                parts.append(f"{len(copied[key])} {one if len(copied[key]) == 1 else many}")
        if parts:
            self._log(oid, "order", f"Order {n} starts with {_joined(parts)} from earlier orders.",
                      data={k: sorted(v) for k, v in copied.items() if v})

    def _portable(self, src: str, files: list, hidden: set[str], value) -> bool:
        """True when every file still has its sha256 and holds no hidden item, and the value holds none either."""
        if holds_sealed(json.dumps(value).encode("utf-8"), hidden):
            return False
        for f in files:
            path = self.runs_dir / src / str(f.get("path", ""))
            if not path.is_file():
                return False
            data = path.read_bytes()
            if hashlib.sha256(data).hexdigest() != f.get("sha256") or holds_sealed(data, hidden):
                return False
        return True

    def _copy_files(self, src: str, *, order_id: str, files: list) -> None:
        """Copy files to the same paths under another order's folder (their names are content-addressed)."""
        for f in files:
            dest = self.runs_dir / order_id / str(f["path"])
            if dest.is_file():
                continue
            dest.parent.mkdir(parents=True, exist_ok=True)
            tmp = dest.with_name(dest.name + f".tmp-{os.getpid()}-{threading.get_ident()}")
            try:
                shutil.copyfile(self.runs_dir / src / str(f["path"]), tmp)
                os.replace(tmp, dest)
            except BaseException:
                tmp.unlink(missing_ok=True)
                raise

    def _join_tasks(self, src: str, oid: str, tool: str) -> None:
        """A tool the blueprint lacks joins the tools of the new order's tasks that had it in the old order."""
        tasks = self.graph(oid).tasks
        for old_task in self.store.order_tasks(src):
            new = tasks.get(old_task.id)
            if tool in old_task.tools and new is not None and tool not in new.tools:
                self.store.update_order_task(oid, replace(new, tools=(*new.tools, tool)))
        self._graphs.pop(oid, None)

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
                for stage, fig in self.stage_money(order_id).items():     # at its stage's limit: double that too
                    if fig["cap"] is not None and fig["spent"] >= fig["cap"]:
                        cap = fig["cap"]
                        while cap <= fig["spent"]:
                            cap *= 2
                        self.store.put_entry(order_id, "orders", f"stage-cap/{stage}", cap, author="person")
                cfg = dict(order["settings"])
                spent = self.spent(order_id)
                if float(cfg.get("order_cap_usd") or 0.0) > 0 and spent >= float(cfg["order_cap_usd"]):
                    while float(cfg["order_cap_usd"]) <= spent:   # resumed at its limit: double it past what is spent
                        cfg["order_cap_usd"] = float(cfg["order_cap_usd"]) * 2
                    fields["settings"] = cfg
            self._holds.pop(order_id, None)
            self.store.update_order(order_id, **fields)
            self._mark(order_id)
            msg = f"The order is now {new.value}."
            if note:
                msg += f" {note}"
            self._log(order_id, "order", msg)

    def update_order_settings(self, order_id: str, settings: Settings | dict) -> None:
        """Replace an open order's settings. New runs use them; a finished order cannot change (DESIGN 5.5 F)."""
        with self._lock, self.store.transaction():
            order = self._order(order_id)
            if order["status"] == OrderStatus.FINISHED.value:
                raise ValueError("This order is finished. Its settings cannot change.")
            new = settings if isinstance(settings, Settings) else Settings.from_dict(settings)
            was_live = self.order_settings(order_id).live()
            if new.live() != was_live and (self.store.attempts(order_id) or any(
                    st.result_version for st in self._states(order_id).values())):
                # made-up results must never count as a chip, nor reach the library of live orders
                raise ValueError(f"This order already holds the work of a {'live' if was_live else 'dry'} run. "
                                 f"Place a new order for a {'live' if new.live() else 'dry'} run.")
            self.store.update_order(order_id, settings=new.to_dict())
            self._holds.pop(order_id, None)
            self.refresh(order_id, force=True)
            self._log(order_id, "order", "The order's settings were changed. New runs use them.")

    def change_order(self, order_id: str, form: dict) -> list[str]:
        """A person changes the order's form (the blueprint's "The order changes"). Returns the changed fields.

        Every posted make and lab task is made stale, and one at work restarts, since each read the old order. Person
        and outside tasks are left alone: their needs move only when something really changed (DESIGN 5.5 D).
        """
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            order = self._order(order_id)
            if order["status"] == OrderStatus.FINISHED.value:
                raise ValueError("This order is finished. Place a new one.")
            states = self._states(order_id)
            if any(st.lease == FOUNDRY_LEASE for st in states.values()):
                raise ValueError("The files are at the foundry. Record its answer first.")
            changed = _changed_fields(order["form"], form)
            if not changed:
                return []
            name = form.get("name") or f"Order {_order_number(order_id)}"
            self.store.put_entry(order_id, "orders", "order/form", form, author="person")
            fields: dict = {"form": form}
            if name != order["name"]:
                fields["name"] = name
            self.store.update_order(order_id, **fields)
            graph = self.graph(order_id)
            for tid, d in graph.tasks.items():
                st = states[tid]
                if d.kind not in ("make", "lab"):
                    continue
                if st.result_version >= 1:
                    st.stale = True
                if st.status is Status.ACTIVE:
                    st.restart = True
                if st.result_version >= 1 or st.status is Status.ACTIVE:
                    self.store.save_state(st)
            self._mark(order_id)
            moved = ", ".join(f"{f} {_show(old)} → {_show(new)}" for f, old, new in changed)
            self._log(order_id, "order", f"A person changed the order: {moved}. Every result is tested again on it.",
                      data={"changed": [f for f, _, _ in changed]})
            self.refresh(order_id)
            return [f for f, _, _ in changed]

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

    def stage_money(self, order_id: str) -> dict[str, dict]:
        """Per stage: {"spent": usd over all runs of its tasks, "cap": usd or None} (DESIGN 5.5 cost schedule).

        The cap is the newest spend_cap_<stage>_usd a task posted, or a cap that "more budget" raised, when that is
        higher. A cap that is not a number above 0 does not count.
        """
        with self._lock:
            graph = self.graph(order_id)
            states = self._states(order_id)
            caps = self._stage_caps(order_id)
            out: dict[str, dict] = {}
            for tid, d in graph.tasks.items():
                out.setdefault(d.stage, {"spent": 0.0, "cap": None})["spent"] += states[tid].spent_total_usd
            for stage, fig in out.items():
                raised = self.store.latest(order_id, "orders", f"stage-cap/{stage}")
                values = [v for v in (caps.get(stage), raised.value if raised is not None else None)
                          if self._is_num(v) and v > 0]
                fig["cap"] = max(values) if values else None
            return out

    def money_left(self, order_id: str, task_id: str) -> float:
        """The smaller of the task's cap minus its spend and its stage's cap minus the stage's spend (DESIGN 5.5)."""
        with self._lock:
            st = self.store.get_state(order_id, task_id)
            left = st.cap_usd - st.spent_usd
            fig = self.stage_money(order_id)[self.graph(order_id).tasks[task_id].stage]
            if fig["cap"] is not None:
                left = min(left, fig["cap"] - fig["spent"])
            return left

    def _stage_caps(self, order_id: str) -> dict[str, float]:
        """The newest spend cap each stage was given by a task's post, from numbers named spend_cap_<stage>_usd."""
        found: dict[str, tuple[float, float]] = {}
        for tid, d in self.graph(order_id).tasks.items():
            home = self._default_page(d)
            if home is None:
                continue
            for e in self.store.entries(order_id, home, prefix=f"{tid}/spend_cap_"):
                name = e.key[len(tid) + 1:]
                if not (name.startswith("spend_cap_") and name.endswith("_usd")):
                    continue
                stage = name[len("spend_cap_"):-len("_usd")]
                if self._is_num(e.value) and e.value > 0 and (stage not in found or e.created_at > found[stage][0]):
                    found[stage] = (e.created_at, float(e.value))
        return {stage: cap for stage, (_, cap) in found.items()}

    def _raise_stage_cap(self, order_id: str, task_id: str, task_cap: float) -> None:
        """"More budget" for a task raises its stage's cap too: to the larger of twice the cap, and the stage's spend
        plus the task's new cap. A stage without a cap is left alone."""
        stage = self.graph(order_id).tasks[task_id].stage
        fig = self.stage_money(order_id)[stage]
        if fig["cap"] is None:
            return
        self.store.put_entry(order_id, "orders", f"stage-cap/{stage}",
                             max(2 * fig["cap"], fig["spent"] + task_cap), author="council")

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
                if st.sit_owed and _done(st) and not self._moving(graph, states, tid):
                    st.sit_owed, st.stale = False, True
                    self.store.save_state(st)
                    self._log(order_id, "stale", f"What the council of {tid} named has been done again. {tid} is tested "
                                                 "again, and its council sits again.", task_id=tid)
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
                self._log(order_id, "finish", self.finish_text(order_id))
            expiries = [st.lease_expires for st in states.values()
                        if st.status is Status.ACTIVE and st.lease is not None and st.lease != FOUNDRY_LEASE
                        and st.lease_expires is not None]
            self._cache[order_id] = min(expiries) if expiries else None

    def finish_text(self, order_id: str) -> str:
        """The sentence that ends an order. It says only what the finish proves (DESIGN 4.1, the foundry kinds)."""
        n = _order_number(order_id)
        settings = self.order_settings(order_id)
        if not settings.live():
            return (f"Dry run finished: every task of order {n} is done and the simulated foundry accepted its files. "
                    "No chip was designed: the files are placeholders.")
        if settings.foundry == "dryrun":
            return (f"Every task of order {n} is done. The foundry was simulated, so nobody has checked or accepted "
                    "these files yet.")
        if settings.foundry == "local-precheck":
            return (f"Every task of order {n} is done. The precheck on this computer passed the signed files, but no "
                    "foundry has seen them yet.")
        return self.blueprint.raw["meta"]["finished"].replace("order 1", f"order {n}")

    def ready_list(self, order_id: str) -> list[str]:
        with self._lock:
            self.refresh(order_id)
            states = self._states(order_id)
            return [tid for tid in self.graph(order_id).rank if states[tid].status is Status.READY]

    def recover(self) -> int:
        """At start-up: give back every lease a loop held (the foundry's lease stays), and delete the hidden tests a
        crash left on the disk. Returns how many leases."""
        count = 0
        with self._lock:
            for oid in self.open_orders():
                checker = self.runs_dir / oid / "checker"
                for left in [checker / "run", *checker.glob("*/*/tests/hidden"), *checker.glob("*/*/sealed")]:
                    shutil.rmtree(left, ignore_errors=True)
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
            if self.holding(order_id) is not None:
                return None
            self.refresh(order_id)
            order = self._order(order_id)
            if order["status"] != OrderStatus.RUNNING.value:
                return None
            cfg = self.order_settings(order_id)
            spent = self.spent(order_id)
            if cfg.order_cap_usd > 0 and spent >= cfg.order_cap_usd:
                note = (f"This order has spent ${spent:.2f} on AI agents, its limit. "
                        "Resume it to double the limit.")
                self.store.update_order(order_id, status=OrderStatus.PARKED, note=note)
                self._mark(order_id)
                self._log(order_id, "order", note)
                return None
            ttl = cfg.lease_ttl_s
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
                st.reopened_read = len(st.reopened)
                st.claim_inputs = {dep: states[dep].result_version for dep in self._deps(graph, tid)}
                if st.sit_owed and not self._moving(graph, states, tid):
                    st.sit_owed = False         # this run is the sitting it was owed
                self.store.save_state(st)
                self._mark(order_id)
                self._log(order_id, "claim", f"{loop_id} took {tid} on a lease.", task_id=tid, loop=loop_id)
                return tid
            return None

    def hold(self, order_id: str, task_id: str, loop_id: str, reason: str, retry_at: float | None) -> None:
        """The service could not work (DESIGN 5.5 E): free the lease with no try or error counted, hold the order.

        A known retry_at is used as it is. Otherwise the wait starts at 60 s and doubles to 900 s while holds
        follow one another. Concurrent holds keep the later end and log only a new reason or a new minute.
        """
        with self._lock, self.store.transaction():
            now = time.time()
            cur = self._holds.get(order_id)
            if retry_at is not None:       # a reset time that has passed still gets the shortest wait
                until, step = max(float(retry_at), now + _HOLD_FIRST_S), None
            else:
                if cur is None or cur.get("step") is None:
                    step = _HOLD_FIRST_S
                elif cur["until"] > now:
                    step = cur["step"]
                else:
                    step = min(cur["step"] * 2, _HOLD_MAX_S)
                until = now + step
            if cur is not None and cur["until"] > now:
                until = max(until, cur["until"])
            st = self.store.get_state(order_id, task_id)
            if st.status is Status.ACTIVE and st.lease == loop_id:
                for a in self.store.attempts(order_id, task_id):
                    if a.outcome == "running" and a.id is not None:
                        self.store.finish_attempt(a.id, "expired", a.cost_usd, reason)
                self._free(st)
                self.store.save_state(st)
            self._mark(order_id)
            clock = self._clock(until)
            if cur is None or cur.get("reason") != reason or self._clock(cur["until"]) != clock:
                self._log(order_id, "hold", f"{reason} The factory waits until {clock} and goes on by itself.",
                          task_id=task_id, loop=loop_id)
            self._holds[order_id] = {"until": until, "reason": reason, "step": step}
            self.refresh(order_id)

    @staticmethod
    def _clock(ts: float) -> str:
        """Local time as HH:MM, with the day when it is not today."""
        at = time.localtime(ts)
        return time.strftime("%H:%M" if at[:3] == time.localtime()[:3] else "%H:%M on %a %d %b", at)

    def holding(self, order_id: str) -> dict | None:
        """{"until": unix time, "reason"} while the order is held, else None."""
        with self._lock:
            cur = self._holds.get(order_id)
            if cur is None or cur["until"] <= time.time():
                return None
            return {"until": cur["until"], "reason": cur["reason"]}

    def clear_hold(self, order_id: str) -> None:
        """Try again now. The doubling of the next hold is kept."""
        with self._lock:
            if order_id in self._holds:
                self._holds[order_id]["until"] = 0.0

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
            st.reopened_read = len(st.reopened)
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
        """The versions a task stands on, and the readable entries on its pages (DESIGN §4.4, 5.5 N)."""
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
            for page in self._read_pages(d):           # every visible entry a dependency wrote, on any page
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
            if "tests" in d.reads:
                add(self.store.entries(order_id, "tests", prefix="rung-gap/"))
            if "journal" in d.reads and d.kind == "lab":   # a lab task reads what the order has learnt
                notes = [e for e in self.store.entries(order_id, "journal")
                         if isinstance(e.value, dict) and e.value.get("kind") in ("finding", "council", "tripwire")]
                notes.sort(key=lambda e: e.created_at)
                add(notes[-200:])
            return {"versions": versions, "entries": entries, "guessed": guessed}

    @staticmethod
    def _read_pages(d: TaskDef) -> list[str]:
        """The pages a dependency's entries are read from: every page, the journal only when the task reads it."""
        return [p for p in PAGES if p != "journal" or "journal" in d.reads]

    def _provenance(self, order_id: str, task_id: str) -> list[dict]:
        return [{"page": e.page, "key": e.key, "version": e.version}
                for e in self.inputs_for(order_id, task_id)["entries"]]

    @staticmethod
    def _never_moves(key: str) -> bool:
        """Keys that are stored but never count as a move (DESIGN 5.5 C, D and G)."""
        parts = key.split("/")
        if parts[0] in ("rung-gap", "machine", "stage-cap"):
            return True
        return len(parts) > 1 and parts[1] in _NEVER_MOVES

    @staticmethod
    def _files(value) -> list[dict]:
        return [f for f in (value.get("files") or []) if isinstance(f, dict)] if isinstance(value, dict) else []

    def rerun_context(self, order_id: str, task_id: str) -> dict | None:
        """What moved since the task's last post, why it was reopened, and what that post made (DESIGN 5.5 D and V).
        None if it never posted."""
        with self._lock:
            self.refresh(order_id)
            st = self.store.get_state(order_id, task_id)
            if st.result_version < 1:
                return None
            graph = self.graph(order_id)
            d = graph.tasks[task_id]
            deps = self._deps(graph, task_id)
            home = self._default_page(d)
            moved: list[dict] = []
            seen: set[tuple] = set()
            for p in self._own_provenance(order_id, task_id):
                page, key = p["page"], p["key"]
                seen.add((page, key))
                if page == "journal" or self._never_moves(key):
                    continue
                cur = self.store.latest(order_id, page, key)
                if cur is None or cur.version == p["version"] or cur.author == task_id:
                    continue
                old = next((e.value for e in self.store.history(order_id, page, key)
                            if e.version == p["version"]), None)
                if key == "order/form":      # only the fields that changed, not the two whole forms
                    diff = _changed_fields(old, cur.value)
                    moved.append({"task": cur.author, "key": key, "old": {f: o for f, o, _ in diff},
                                  "new": {f: n for f, _, n in diff}, "unit": None})
                elif key.endswith("/artifacts") and len(key.split("/")) == 2:
                    item = self._files_moved(old, cur.value)
                    if item is not None:
                        moved.append({"task": cur.author, "key": key, **item, "unit": None})
                elif cur.value != old:
                    moved.append({"task": cur.author, "key": key, "old": old, "new": cur.value, "unit": cur.unit})
            for page in self._read_pages(d):           # dependency entries that did not exist at the last post
                for dep in deps if page != "journal" else ():
                    for e in self.store.entries(order_id, page, author=dep):
                        if (page, e.key) in seen or self._never_moves(e.key):
                            continue
                        if e.key.endswith("/artifacts") and len(e.key.split("/")) == 2:
                            item = self._files_moved(None, e.value)
                            if item is not None:
                                moved.append({"task": e.author, "key": e.key, **item, "unit": None})
                        else:
                            moved.append({"task": e.author, "key": e.key, "old": None, "new": e.value,
                                          "unit": e.unit})
            summ = self.store.latest(order_id, home, f"{task_id}/summary") if home else None
            arts = self.store.latest(order_id, home, f"{task_id}/artifacts") if home else None
            numbers = []
            for page in d.writes:
                if page == "journal":
                    continue
                for e in self.store.entries(order_id, page, author=task_id):
                    name = e.key[len(task_id) + 1:] if e.key.startswith(f"{task_id}/") else ""
                    if name and name not in RESERVED_NAMES and "/" not in name:
                        numbers.append({"name": name, "value": e.value, "unit": e.unit, "rung": e.rung,
                                        "page": page})
            files = [{k: f.get(k) for k in ("name", "path", "sha256")} for f in self._files(arts.value)] if arts else []
            return {"moved": moved, "reopened": list(st.reopened), "version": st.result_version,
                    "previous": {"numbers": numbers, "summary": summ.value if summ is not None else "",
                                 "artifacts": files}}

    def last_post(self, order_id: str, task_id: str) -> Attempt | None:
        """The attempt whose folder holds the result of the task's last post (DESIGN 5.5 U)."""
        with self._lock:
            attempt_id = self.store.get_state(order_id, task_id).post_attempt
            return self.store.get_attempt(attempt_id) if attempt_id is not None else None

    def _own_provenance(self, order_id: str, task_id: str) -> list[dict]:
        """What the task's latest post stood on: its summary's inputs, else those of its newest entry."""
        graph = self.graph(order_id)
        home = self._default_page(graph.tasks[task_id])
        summ = self.store.latest(order_id, home, f"{task_id}/summary") if home else None
        if summ is not None:
            return [dict(p) for p in summ.inputs]
        cands = [e for page in PAGES for e in self.store.entries(order_id, page, author=task_id) if e.inputs]
        if not cands:
            return []
        return [dict(p) for p in max(cands, key=lambda e: e.created_at).inputs]

    def _files_moved(self, old, new) -> dict | None:
        """The files that differ between two artifacts entries, as old and new lists (None when they match)."""
        old_files, new_files = self._files(old), self._files(new)
        old_set = {(f.get("name"), f.get("sha256")) for f in old_files}
        new_set = {(f.get("name"), f.get("sha256")) for f in new_files}
        gone = [{"name": f.get("name"), "sha256": f.get("sha256")} for f in old_files
                if (f.get("name"), f.get("sha256")) not in new_set]
        added = [{"name": f.get("name"), "sha256": f.get("sha256")} for f in new_files
                 if (f.get("name"), f.get("sha256")) not in old_set]
        if not gone and not added:
            return None
        return {"old": gone or None, "new": added}

    def rung_gaps(self, order_id: str) -> list[dict]:
        """How far each rung has been off its estimate, grouped by (from, to) rung (DESIGN 5.5 G)."""
        with self._lock:
            groups: dict[tuple, list] = {}
            for e in self.store.entries(order_id, "tests", prefix="rung-gap/"):
                if isinstance(e.value, dict):
                    groups.setdefault((e.value.get("from"), e.value.get("to")), []).append(e.value.get("off"))

            def rank(r) -> int:
                return RUNGS.index(r) if r in RUNGS else len(RUNGS)

            out = []
            for (lo, hi) in sorted(groups, key=lambda k: (rank(k[0]), rank(k[1]))):
                offs = groups[(lo, hi)]
                vals = [o for o in offs if self._is_num(o)]
                out.append({"from": lo, "to": hi, "count": len(offs),
                            "median": statistics.median(vals) if vals else None,
                            "worst": max(vals) if vals else None})
            return out

    def sealed_items(self, order_id: str) -> list[dict]:
        """The hidden items of every sealed file: [{"task","name","items"}]. Only the engine and checkers read them."""
        with self._lock:
            out = []
            for d in self.graph(order_id).tasks.values():
                if "seal-tests" not in d.tools:
                    continue
                prefix = f"{d.id}/sealed/"
                for e in self.store.entries(order_id, "tests", prefix=prefix, include_hidden=True):
                    out.append({"task": d.id, "name": e.key[len(prefix):], "items": e.value["items"]})
            return out

    def register_ruler(self, order_id: str, task_id: str, name: str, source: Path, description: str) -> bool:
        """The checker writes a missing ruler (DESIGN 5.5 A). True only if it was missing and is now locked."""
        d = self.task_def(order_id, task_id)
        if name not in d.tools or not self.blueprint.is_ruler(name) or not self._is_missing(order_id, name):
            return False
        rel, sha, _ = self._stash(order_id, f"tools/{name}", Path(source))
        with self._lock, self.store.transaction():
            if not self._is_missing(order_id, name):
                return False
            value = dict(self.store.latest(order_id, "tools", name).value)
            value.update({"description": description, "ruler": True, "status": "ready", "path": rel,
                          "sha256": sha, "written_for": task_id})
            value.setdefault("builders", self.blueprint.tool_builders(name))
            self.store.put_entry(order_id, "tools", name, value, author="checker")
            self._stale_on_tool_change(order_id, {name}, exclude=task_id)
            self._log(order_id, "tool",
                      f"The checker of {task_id} wrote the missing ruler {name}. It is locked from now on.",
                      task_id=task_id)
            return True

    def _is_missing(self, order_id: str, name: str) -> bool:
        e = self.store.latest(order_id, "tools", name)
        return e is not None and isinstance(e.value, dict) and e.value.get("status") == "missing"

    def change_ruler(self, order_id: str, task_id: str, name: str, source: Path, description: str,
                     record: dict) -> bool:
        """Accept a council vote to change a ready ruler (DESIGN 5.5 A). False when it is not allowed."""
        d = self.task_def(order_id, task_id)
        if name not in d.tools or not self.blueprint.is_ruler(name) or not self._is_ready(order_id, name):
            return False
        rel, sha, _ = self._stash(order_id, f"tools/{name}", Path(source))
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            if not self._is_ready(order_id, name):
                return False
            value = dict(self.store.latest(order_id, "tools", name).value)
            value.update({"description": description, "status": "ready", "path": rel, "sha256": sha,
                          "changed_by": "council", "council": record.get("id")})
            self.store.put_entry(order_id, "tools", name, value, author="council")
            judged = self._reopen_for_ruler(order_id, task_id, record, name)
            self._stale_on_tool_change(order_id, {name}, exclude=None)
            text = f"The council accepted {task_id}'s change to the ruler {name}."
            if judged:
                text += f" What it judged is tested again: {', '.join(judged)}."
            self._log(order_id, "tool", text, task_id=task_id, data={"ruler": name, "tested": judged})
            self._mark(order_id)
            self.refresh(order_id)
            return True

    def _reopen_for_ruler(self, order_id: str, task_id: str, record: dict, ruler: str) -> list[str]:
        """A changed ruler tests again every posted task that lists it, and the tasks the council named (DESIGN 5.5 A).

        The task that asked is left out. Returns the posted tasks that list the ruler, in graph order, for the event.
        """
        graph = self.graph(order_id)
        why = {"by": task_id, "ruler": ruler,
               **{k: str(record.get(k) or "") for k in ("question", "choice", "argument")}}
        named = []
        for r in record.get("reopen") or []:
            if r in graph.tasks:
                named.append(r)
            else:
                self._journal(order_id, task_id, f"The council asked to reopen {r}, which is not a task of this order.",
                              "finding")
        judged = [tid for tid, d in graph.tasks.items()
                  if tid != task_id and ruler in d.tools and self.store.get_state(order_id, tid).result_version >= 1]
        for tid in dict.fromkeys([*named, *judged]):
            if tid != task_id and graph.tasks[tid].kind != "outside":
                self._reopen_one(order_id, self.store.get_state(order_id, tid), why)
        return judged

    def _is_ready(self, order_id: str, name: str) -> bool:
        e = self.store.latest(order_id, "tools", name)
        return e is not None and isinstance(e.value, dict) and e.value.get("status") == "ready"

    def _stale_on_tool_change(self, order_id: str, tools: set[str] | None, exclude: str | None) -> list[str]:
        """A tool got a new version: every posted task whose redo says so reruns (DESIGN 5.5 flow-check).

        tools: the tools that changed, and only tasks that list one of them count. None: any tool or the process kit
        changed, so every task whose redo says so counts. A task at work restarts, the others go stale.
        Returns the tasks, in graph order.
        """
        graph = self.graph(order_id)
        out = []
        for tid, d in graph.tasks.items():
            if tid == exclude or not d.redo or TOOL_REDO not in d.redo:
                continue
            if tools is not None and not tools & set(d.tools):
                continue
            st = self.store.get_state(order_id, tid)
            if st.result_version < 1:
                continue
            if st.status is Status.ACTIVE:
                st.restart = True
            else:
                st.stale = True
            self.store.save_state(st)
            out.append(tid)
        if out:
            self._mark(order_id)
        return out

    def check_machine(self, order_id: str, versions: dict) -> list[str]:
        """Keep what this computer runs (DESIGN 7.4). The first time it only stores them; a change reruns the tasks
        whose redo says a tool version changes. Returns the keys that changed."""
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            prev = self.store.latest(order_id, "tools", MACHINE_KEY)
            if prev is None:
                self.store.put_entry(order_id, "tools", MACHINE_KEY, dict(versions), author="factory")
                return []
            old = prev.value if isinstance(prev.value, dict) else {}
            diff = sorted(k for k in set(old) | set(versions) if old.get(k) != versions.get(k))
            if not diff:
                return []
            self.store.put_entry(order_id, "tools", MACHINE_KEY, dict(versions), author="factory")
            stale = self._stale_on_tool_change(order_id, None, exclude=None)
            changes = ", ".join(f"{k} {_show(old.get(k))} → {_show(versions.get(k))}" for k in diff)
            text = f"This computer changed: {changes}."
            if stale:
                text += f" {_runs_again(stale)}"
            self._log(order_id, "order", text, data={"changed": diff})
            self._mark(order_id)
            self.refresh(order_id)
            return diff

    def post(self, order_id: str, task_id: str, loop_id: str, attempt_id: int | None, answer: dict,
             used_versions: dict, approach_dir: Path | None, held: bool = False) -> None:
        """Write a maker's answer to the pages, move the task to DONE, and reach its dependents (DESIGN §4.5).
        held: it is the earlier answer, which passed its test again on the inputs as they are now (§5.5 U).

        Files are hashed and copied before the engine lock is taken (the copies are content-addressed, so an
        unused copy is harmless). The lease is checked again under the lock, before anything is written.
        ValueError when a task that seals test items hands over none, a list that cannot be sealed, or an answer
        that holds a sealed item outside the items file (§5.5 H).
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
                    if d.kind == "lab":
                        self._finish_requests(order_id, d)
                graph = self.graph(order_id)
                oracles = ", ".join(d.oracle) or "no oracle"
                self._land(order_id, task_id, used_versions, changed, "pass",
                           f"{task_id} still holds: its earlier result passed its test on the numbers as they are now."
                           if held else f"{task_id} passed its test ({oracles}).", loop=loop_id,
                           data={"to": graph.dependents(task_id)}, attempt_id=attempt_id)

    def _finish_planned(self, order_id: str) -> None:
        """A request of the blueprint is done once every task it names has posted (DESIGN 4.8). One that a lab task
        answers is done as soon as that lab task posts (_finish_requests). One that names no task is left."""
        graph = self.graph(order_id)
        states = self._states(order_id)
        for e in self.store.entries(order_id, "requests"):
            v = e.value
            if not isinstance(v, dict) or v.get("status") != "planned":
                continue
            tasks = [t for t in v.get("tasks") or [] if t in graph.tasks]
            if tasks and all(states[t].result_version >= 1 for t in tasks):
                self.store.put_entry(order_id, "requests", e.key, {**v, "status": "done"}, author="factory")

    def _finish_requests(self, order_id: str, d: TaskDef) -> None:
        """A lab task's first post answers its requests: the requests page shows them as done."""
        for key in d.req:
            e = self.store.latest(order_id, "requests", key)
            if e is not None and isinstance(e.value, dict) and e.value.get("status") != "done":
                self.store.put_entry(order_id, "requests", key, {**e.value, "status": "done"}, author=d.id)

    def _stash_answer(self, order_id: str, d: TaskDef, answer: dict, approach_dir: Path | None) -> dict:
        """Hash and copy the answer's files. Runs without the engine lock.

        Keys: ("artifact", name), ("tool", name) and ("seal", file). A file value is (path under runs/<order>,
        sha256, bytes), or None when the file is missing or lies outside the approach folder. A seal value is the
        split made by _seal_items (or {"error": ...}). Only what the task may write is copied.
        """
        out: dict = {}
        home = self._default_page(d)
        if home is not None:
            seals = "seal-tests" in d.tools
            if seals:                        # first: a list that cannot be sealed stops the post before any copy
                out = self._stash_seals(order_id, d, answer, approach_dir)
            names = list(answer.get("artifacts") or [])
            if "library" in d.writes:
                names += [f for block in answer.get("library") or [] for f in block.get("files") or []]
            for name in names:
                if ("artifact", name) not in out:
                    src = self._inside(approach_dir, name)
                    out[("artifact", name)] = self._stash(order_id, d.id, src) if src is not None else None
            if seals:
                self._refuse_sealed_copies(order_id, out)
        if "tools" in d.writes:
            for t in answer.get("tools") or []:
                name = t.get("name", "")
                if name not in d.tools and not self._may_add_tool(d, name):
                    continue
                src = self._inside(approach_dir, t.get("file", ""))
                out[("tool", name)] = self._stash(order_id, f"tools/{name}", src) if src is not None else None
        return out

    def _stash_seals(self, order_id: str, d: TaskDef, answer: dict, approach_dir: Path | None) -> dict:
        """Split every items file the answer hands over. ValueError when there is none, or when one cannot be sealed:
        the tasks that count on the hidden items must not start without them."""
        out: dict = {}
        hidden: set[str] = set()
        for seal in answer.get("seal") or []:
            file = str(seal.get("file", ""))
            info = self._seal_items(order_id, d, file, seal.get("hidden_share"), approach_dir)
            if "error" in info:
                raise ValueError(f"The test items could not be sealed: {info['error']}")
            out[("seal", file)] = info
            out[("artifact", info["name"])] = info["stored"]
            hidden |= sealed_texts(info["items"]) - sealed_texts(info["open_items"])   # an open item may appear
        if not out:
            raise ValueError('The answer seals no test items. List the file that holds them under "seal".')
        # The rest of the answer (summary, numbers, notes, journal, requests, tools) carries counts, never items.
        rest = {key: value for key, value in answer.items() if key != "seal"}
        if holds_sealed(json.dumps(rest).encode("utf-8"), hidden):
            raise ValueError("The answer holds a sealed item outside the items file. "
                             "Post counts and seeds, never the items.")
        return out

    def _refuse_sealed_copies(self, order_id: str, stashed: dict) -> None:
        """Mark every stashed artifact that is the items file or holds a hidden item, and delete the copy: nothing
        may carry one out."""
        splits = [info for (kind, _), info in stashed.items() if kind == "seal"]
        texts = {t for info in splits for item in info["items"] for t in sealed_texts(item)}
        whole = {info["sha256"] for info in splits}
        own = {info["name"] for info in splits}
        for (kind, name), stored in list(stashed.items()):
            if kind != "artifact" or name in own or not isinstance(stored, tuple):
                continue
            path = self.runs_dir / order_id / stored[0]
            if stored[1] in whole or holds_sealed(path.read_bytes(), texts):
                path.unlink(missing_ok=True)
                stashed[(kind, name)] = SEALED_COPY

    def _seal_items(self, order_id: str, d: TaskDef, file: str, share_raw, approach_dir: Path | None) -> dict:
        """Split one items file with a secret draw (DESIGN 5.5 H). Returns the split, or {"error": why}.

        The seed is reused when the hidden entry already holds the same split, so a rerun moves nothing.
        """
        src = self._inside(approach_dir, file)
        if src is None:
            return {"error": f"{file} is missing or outside its folder."}
        if src.stat().st_size > _SEAL_MAX_BYTES:
            return {"error": f"{file} is larger than 20 MB."}
        try:
            data = src.read_bytes()
            items = json.loads(data)
        except (OSError, ValueError):
            return {"error": f"{file} is not JSON."}
        if not isinstance(items, list) or len(items) < 2:
            return {"error": f"{file} must be a JSON list of at least 2 items."}
        stem = Path(file).stem
        if not re.fullmatch(NAME_RE, stem):
            return {"error": f"{file} has a name that is not allowed."}
        try:
            share = float(share_raw) if share_raw is not None else 0.5
        except (TypeError, ValueError):
            share = 0.5
        if not math.isfinite(share):
            share = 0.5
        share = min(0.9, max(0.1, share))
        n = len(items)
        prev = self.store.latest(order_id, "tests", f"{d.id}/sealed/{stem}", include_hidden=True)
        seed = None
        if (prev is not None and isinstance(prev.value, dict) and prev.value.get("count") == n
                and prev.value.get("hidden_share") == share and isinstance(prev.value.get("seed"), int)):
            if self._split(items, prev.value["seed"], share)[1] == prev.value.get("items"):
                seed = prev.value["seed"]
        if seed is None:
            seed = secrets.randbelow(2 ** 31)
        open_items, hidden_items = self._split(items, seed, share)
        open_name = f"sealed-open-{stem}.json"
        open_data = (json.dumps(open_items, indent=2) + "\n").encode("utf-8")
        stored = self._stash_bytes(order_id, d.id, open_name, open_data)
        return {"name": open_name, "stored": stored, "sha256": hashlib.sha256(data).hexdigest(), "file": file,
                "stem": stem, "items": hidden_items, "open_items": open_items,
                "seed": seed, "hidden_share": share, "count": n}

    @staticmethod
    def _split(items: list, seed: int, share: float) -> tuple[list, list]:
        """The same draw as tools/builtin/seal_tests.py, with at least one item on each side. (open, hidden)."""
        n = len(items)
        n_hidden = min(max(1, math.floor(share * n + 0.5)), n - 1)
        order = list(range(n))
        random.Random(seed).shuffle(order)
        hidden_idx = set(order[:n_hidden])
        return ([x for i, x in enumerate(items) if i not in hidden_idx],
                [x for i, x in enumerate(items) if i in hidden_idx])

    def _refuse_page(self, order_id: str, task_id: str, page: str) -> None:
        self._log(order_id, "error",
                  f"{task_id} tried to write to the {page} page, which it does not own. The write was refused.",
                  task_id=task_id)

    def _find_latest(self, order_id: str, key: str) -> Entry | None:
        """The newest visible entry under this key on any page (a checked estimate may sit on any page)."""
        for page in PAGES:
            e = self.store.latest(order_id, page, key)
            if e is not None:
                return e
        return None

    @staticmethod
    def _is_num(x) -> bool:
        return isinstance(x, (int, float)) and not isinstance(x, bool) and math.isfinite(x)

    def _note_gap(self, order_id: str, measured_key: str, rung: str, value, unit, est_key: str,
                  estimate: Entry | None) -> None:
        """Write rung-gap/<task>.<name> when an earlier estimate sat on a lower rung (DESIGN 5.5 G). Never a move."""
        if estimate is None or estimate.rung not in RUNGS or rung not in RUNGS:
            return
        if estimate.rung == "ref" or RUNGS.index(estimate.rung) >= RUNGS.index(rung):
            return
        if not (self._is_num(estimate.value) and self._is_num(value)):
            return
        off = None if value == 0 else abs(value - estimate.value) / abs(value)
        gap = {"from": estimate.rung, "to": rung,
               "estimate": {"key": est_key, "value": estimate.value, "unit": estimate.unit},
               "measured": {"key": measured_key, "value": value, "unit": unit}, "off": off}
        self.store.put_entry(order_id, "tests", "rung-gap/" + measured_key.replace("/", ".", 1), gap,
                             author="factory")

    @staticmethod
    def _rung_for(d: TaskDef, claimed: str | None) -> str | None:
        """The rung a number is kept at (DESIGN 5.5 Library): its own rung or lower, and ref only for a ref task.

        A task without a rung keeps what it claims. Anything else is kept at the task's own rung.
        """
        if d.rung is None:
            return claimed
        if claimed is None:
            return d.rung
        if d.rung == "ref":
            allowed = ("ref", "guess", "model")
        else:
            allowed = RUNG_CHAIN[:RUNG_CHAIN.index(d.rung) + 1] if d.rung in RUNG_CHAIN else tuple(RUNGS)
        return claimed if claimed in allowed else d.rung

    def _band_of(self, raw) -> tuple[float, float] | None:
        """A band [low, high] of two finite numbers with low <= high, or None (DESIGN 5.5 band)."""
        if not isinstance(raw, (list, tuple)) or len(raw) != 2:
            return None
        low, high = raw
        if not (self._is_num(low) and self._is_num(high) and low <= high):
            return None
        return float(low), float(high)

    def _band_check(self, order_id: str, tid: str, est: str, value, unit: str | None) -> None:
        """A number that measures an estimate again, outside the band that estimate's task assumed, reopens that task.

        At most BAND_CHECK_LIMIT reopenings per estimate and order. After that only a finding goes to the journal.
        """
        est_task, _, est_name = est.partition("/")
        if est_task == tid or not est_name or not self._is_num(value) or est_task not in self.graph(order_id).tasks:
            return
        bands = self._find_latest(order_id, f"{est_task}/bands")
        band = bands.value.get(est_name) if bands is not None and isinstance(bands.value, dict) else None
        if not band:
            return
        estimate = self._find_latest(order_id, est)
        est_unit = ((estimate.unit if estimate is not None else None) or "").strip()
        measured_unit = (unit or "").strip()
        if est_unit and measured_unit and est_unit != measured_unit:     # a value in nJ is never checked against pJ
            self._journal(order_id, tid, f"{tid} measured {est} in {measured_unit}, but its band is in {est_unit}, "
                                         "so they were not compared.", "finding")
            return
        if band[0] <= value <= band[1]:
            return
        if sum(1 for ev in self.store.events(order_id, limit=10 ** 9)
               if ev.kind == "stale" and ev.data == {"band": est}) >= BAND_CHECK_LIMIT:
            self._journal(order_id, tid, f"{tid} measured {est} outside its band again. It was reopened "
                                         f"{BAND_CHECK_LIMIT} times for this already.", "finding")
            return
        measured = f"{value} {unit}" if unit else f"{value}"
        why = {"by": tid, "question": f"{tid} measured {est} as {measured}, outside the band {band[0]} to {band[1]} "
                                      f"that {est_task} assumed.", "choice": "", "argument": "", "ruler": None}
        if self._reopen_one(order_id, self.store.get_state(order_id, est_task), why):
            self._log(order_id, "stale", f"{tid} measured {est} outside its band. {est_task} runs again.",
                      task_id=est_task, data={"band": est})

    def _write_answer(self, order_id: str, d: TaskDef, answer: dict, attempt_id: int | None,
                      prov: list[dict], stashed: dict) -> bool:
        """Write numbers, summary, artifacts, library, requests, tools and journal. True if a changing entry moved.

        The summary, the notes and the rung gaps are stored but never count as a move (DESIGN 5.5 C and G).
        """
        tid = d.id
        writes = set(d.writes)
        default = self._default_page(d)
        changed = False
        numbers = answer.get("numbers") or []
        if numbers and default is None:
            self._log(order_id, "error",
                      f"{tid} has no page it may write to, so its numbers were refused.", task_id=tid)
            numbers = []
        notes: dict = {}
        bands: dict = {}
        refused: list[str] = []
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
            key = f"{tid}/{name}"
            unit = n.get("unit") or None
            claimed = n.get("rung") or None
            rung = self._rung_for(d, claimed)
            if claimed is not None and rung != claimed:
                refused.append(name)
            before = self.store.latest(order_id, page, key)
            _, wrote = self.store.put_entry(order_id, page, key, n.get("value"), author=tid,
                                            rung=rung, unit=unit, attempt_id=attempt_id, inputs=prov)
            changed = changed or wrote
            if wrote and before is not None:      # the same key posted again at a higher rung
                self._note_gap(order_id, key, rung, n.get("value"), unit, key, before)
            est = n.get("checks")
            if isinstance(est, str) and est and est != key:
                self._note_gap(order_id, key, rung, n.get("value"), unit, est, self._find_latest(order_id, est))
                if wrote:
                    self._band_check(order_id, tid, est, n.get("value"), unit)
            if isinstance(n.get("note"), str) and n["note"].strip():
                notes[name] = n["note"].strip()
            band = self._band_of(n.get("band"))
            if band is not None:
                bands[name] = list(band)
        if refused:
            self._log(order_id, "error",
                      f"{tid} claimed a rung it does not reach for {', '.join(refused)}. They are kept at {d.rung}.",
                      task_id=tid)
        home = default      # summary, notes and artifacts live on the task's home page (DESIGN §5.4)
        if home is not None:
            self.store.put_entry(order_id, home, f"{tid}/summary", answer.get("summary", ""),
                                 author=tid, attempt_id=attempt_id, inputs=prov)
            if notes:
                self.store.put_entry(order_id, home, f"{tid}/notes", notes, author=tid,
                                     attempt_id=attempt_id, inputs=prov)
            if bands:
                self.store.put_entry(order_id, home, f"{tid}/bands", bands, author=tid,
                                     attempt_id=attempt_id, inputs=prov)
        seal_answers = answer.get("seal") or []
        arts = list(dict.fromkeys(answer.get("artifacts") or []))
        sealed_files = {Path(str(s.get("file", ""))) for s in seal_answers}

        def kept(names: list[str]) -> list[dict]:
            """The copies of these files, as a page value lists them. A file that was not kept is left out and logged."""
            files = []
            for name in names:
                info = stashed.get(("artifact", name))
                if Path(name) in sealed_files or info == SEALED_COPY:
                    self._log(order_id, "error",
                              f"{tid} listed {name}, which holds sealed items. It was not kept.", task_id=tid)
                elif info is None:
                    self._log(order_id, "error",
                              f"{tid} listed {name}, which is missing or outside its folder. It was skipped.",
                              task_id=tid)
                else:
                    files.append({"name": name, "path": info[0], "sha256": info[1], "bytes": info[2]})
            return files

        for seal in seal_answers:
            file = str(seal.get("file", ""))
            info = stashed.get(("seal", file))
            if info is None:
                self._log(order_id, "error", f"{tid} could not seal {file}. It lists no seal-tests tool or writes no "
                                             "page. It was skipped.", task_id=tid)
                continue
            self.store.put_entry(order_id, "tests", f"{tid}/sealed/{info['stem']}",
                                 {"items": info["items"], "seed": info["seed"],
                                  "hidden_share": info["hidden_share"], "count": info["count"]},
                                 author="factory", hidden=True, attempt_id=attempt_id)
            if info["name"] not in arts:
                arts.append(info["name"])
        if arts and home is None:
            self._log(order_id, "error", f"{tid} writes no page, so its files were not kept.", task_id=tid)
        elif arts:
            files = kept(arts)
            if files:
                _, wrote = self.store.put_entry(order_id, home, f"{tid}/artifacts", {"files": files},
                                                author=tid, attempt_id=attempt_id, inputs=prov)
                changed = changed or wrote
        for lib in answer.get("library") or []:
            if "library" not in writes:
                self._refuse_page(order_id, tid, "library")
                continue
            why = self._name_error(lib["name"])      # a name with a slash would be another task's entry
            if why is not None:
                self._log(order_id, "error", f"{tid} used a block name {why}: {lib['name']}.", task_id=tid)
                continue
            value = {"description": lib.get("description", ""), "files": kept(lib.get("files") or []),
                     "task": tid, "rung": d.rung}
            _, wrote = self.store.put_entry(order_id, "library", lib["name"], value, author=tid, rung=d.rung,
                                            attempt_id=attempt_id, inputs=prov)
            changed = changed or wrote
        for r in answer.get("requests") or []:
            self.open_request(order_id, tid, r["kind"], r["title"], r["detail"], made_by=r.get("made_by"))
        for t in answer.get("tools") or []:
            self._accept_tool(order_id, d, t, attempt_id, stashed)
        for j in answer.get("journal") or []:
            self._journal(order_id, tid, j.get("finding", ""), "finding", rerun=j.get("rerun"))
        return changed

    def _accept_tool(self, order_id: str, d: TaskDef, t: dict, attempt_id: int | None, stashed: dict) -> None:
        """A tool a task built or changed: accepted only if the tools rules allow it (DESIGN §7.2)."""
        name = t.get("name", "")
        new = self._may_add_tool(d, name)
        taken = self.store.latest(order_id, "tools", name) if new else None
        if taken is not None:
            self._log(order_id, "error", f"{d.id} may not add {name}: {taken.author} made a tool with that name.",
                      task_id=d.id)
            return
        allowed = new or (name in d.tools and "tools" in d.writes and self._registry().may_change(d, name))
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
                 "builders": [d.id] if d.dynamic else self.blueprint.tool_builders(name),
                 "status": "ready", "path": rel, "sha256": sha}
        _, wrote = self.store.put_entry(order_id, "tools", name, value, author=d.id, attempt_id=attempt_id)
        if wrote:
            self._stale_on_tool_change(order_id, {name}, exclude=d.id)
        if new:
            self._hand_out_tool(order_id, d, name)

    def _may_add_tool(self, d: TaskDef, name: str) -> bool:
        """A lab task that was asked for a tool may add one the factory does not have (DESIGN §7.2)."""
        return (d.dynamic and d.kind == "lab" and "tools" in d.writes and name not in d.tools
                and name not in self.blueprint.tool_names() and self._name_error(name) is None)

    def _hand_out_tool(self, order_id: str, lab: TaskDef, name: str) -> None:
        """The new tool joins the tools of the lab task, which may change it later, and of the task that asked."""
        asked = [e.value.get("from_task") for e in (self.store.latest(order_id, "requests", key) for key in lab.req)
                 if e is not None and isinstance(e.value, dict)]
        tasks = self.graph(order_id).tasks
        for tid in (lab.id, *asked):
            if tid in tasks and name not in tasks[tid].tools:
                self.store.update_order_task(order_id, replace(tasks[tid], tools=(*tasks[tid].tools, name)))
        self._graphs.pop(order_id, None)

    def _land(self, order_id: str, task_id: str, used: dict, changed: bool, kind: str, message: str,
              loop: str | None = None, data: dict | None = None, attempt_id: int | None = None) -> None:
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
        late = st.restart          # the order, a tool or an input changed after the run's last look: it is tested again
        st.restart = False
        st.approach_hint = None    # the council's hint was for the try that is now posted
        st.errors = 0
        st.inputs = {k: int(v) for k, v in dict(used).items()}
        # a reason to reopen that came after the run read its inputs is still open. A person reads them all at once.
        st.reopened = [] if kind == "sign" else st.reopened[st.reopened_read:]
        st.reopened_read = 0
        if attempt_id is not None:
            st.post_attempt = attempt_id
        if order_id in self._holds:
            self._holds[order_id]["step"] = None    # a successful post clears the doubling of holds
        current = self._current_versions(order_id, task_id)
        st.stale = late or bool(st.reopened) or any(st.inputs.get(dep, 0) != v for dep, v in current.items())
        self.store.save_state(st)
        self._finish_planned(order_id)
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
        kind 'void' (a maker broke a rule, P5 or P8): nothing is journaled and no test is written, because the
        task loop journaled the breach when it found it. The try still counts. The case is not used.
        Every kind counts the try. Returns 'retry' or 'council'."""
        if kind not in ("case", "finding", "void"):
            raise ValueError(f"Unknown failure kind {kind!r}.")
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            self._require_lease(order_id, task_id, loop_id)
            st = self.store.get_state(order_id, task_id)
            n = st.tries
            if kind != "void":
                self._journal(order_id, task_id, case, kind)
            if kind == "case":
                self.store.put_entry(order_id, "tests", f"{task_id}/case/{n}", {"case": case, "try": n},
                                     author="factory", attempt_id=attempt_id)
                msg = (f"{task_id} failed its test on try {n}. "
                       "The case that broke it goes to the journal and becomes a test.")
            elif kind == "finding":
                msg = f"{task_id} failed on try {n}. The finding goes to the journal."
            else:
                msg = f"{task_id} broke a rule on try {n}, so the try was voided."
            self._log(order_id, "fail", msg, task_id=task_id, loop=loop_id, data={"try": n})
            st.tries = n + 1
            st.last_outcome = "fail"
            fig = self.stage_money(order_id)[self.graph(order_id).tasks[task_id].stage]
            stage_used = fig["cap"] is not None and fig["spent"] >= fig["cap"]
            council = st.tries > st.max_tries or st.spent_usd >= st.cap_usd or stage_used
            st.step = Step.COUNCIL if council else Step.JOURNAL
            self.store.save_state(st)
            self._mark(order_id)
            return "council" if council else "retry"

    def _reopen(self, order_id: str, task_id: str, record: dict, ruler: str | None = None) -> list[str]:
        """Reopen the known tasks in record["reopen"] and tell each one why (DESIGN 5.5 V); journal the unknown ids.
        ruler: the reopening is about this changed ruler, so the task's result only has to be tested again.

        Returns the known ids. Called inside the caller's lock and transaction.
        """
        graph = self.graph(order_id)
        why = {"by": task_id, "ruler": ruler,
               **{k: str(record.get(k) or "") for k in ("question", "choice", "argument")}}
        known: list[str] = []
        for r in record.get("reopen") or []:
            if r in graph.tasks:
                known.append(r)
            else:
                self._journal(order_id, task_id,
                              f"The council asked to reopen {r}, which is not a task of this order.", "finding")
        for r in known:
            if graph.tasks[r].kind != "outside" and self._reopen_one(order_id, self.store.get_state(order_id, r), why):
                self._log(order_id, "council", f"The council reopened {r}. It reruns on the real numbers.",
                          task_id=r, data=why)       # the foundry step reopens by itself, when its signature does
        return known

    def _reopen_one(self, order_id: str, st: TaskState, why: dict) -> bool:
        """Put a posted task back to work with the reason. A run in progress starts over, so that it reads the reason.
        False when there is nothing to reopen: it never posted, or it is the task that decides, at work right now."""
        busy = st.status is Status.ACTIVE
        if st.result_version < 1 or (busy and st.task_id == why["by"]):
            return False
        st.reopened.append(why)
        if busy:
            st.restart = True
        else:
            st.stale = True
        self.store.save_state(st)
        return True

    def sit_again(self, order_id: str, task_id: str) -> None:
        """This task's closing council wants something changed first, so it is owed another sitting. refresh() calls it
        as soon as nothing before the task is changing any more, also when no number moved (DESIGN 5.6)."""
        with self._lock, self.store.transaction():
            st = self.store.get_state(order_id, task_id)
            st.sit_owed = True
            self.store.save_state(st)
            self._mark(order_id)

    def apply_council(self, order_id: str, task_id: str, decision: dict) -> None:
        """Apply the council's choice: more budget, another approach, the fallback, or park; reopen what it lists.
        For a lab task that a request made, the fallback is to go on without it (DESIGN §4.8).

        choice None means the council had no quorum (DESIGN §5.0): the order is parked with the argument as its note.
        A decision that already has an "id" was stored by the council, so it is not stored again.
        """
        choice = decision.get("choice")
        no_quorum = choice is None
        if not no_quorum and choice not in COUNCIL_CAP_OPTIONS:
            raise ValueError(f"Unknown council choice {choice!r}.")
        argument = str(decision.get("argument") or "")
        if no_quorum and not argument:
            argument = _NO_QUORUM
        tripwire = str(decision.get("tripwire") or "").strip()
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            reopen = self._reopen(order_id, task_id, decision)
            let_go = choice == "the fallback" and self.optional(order_id, task_id)
            st = self.store.get_state(order_id, task_id)
            st.councils += 1
            if let_go:
                pass                      # below: its state ends there
            elif choice == "more budget":
                st.cap_usd *= 2
                st.max_tries += 2
                self._raise_stage_cap(order_id, task_id, st.cap_usd)
            elif choice == "the fallback":
                st.max_tries += 2
                st.approach_hint = self._fallback_hint(order_id, task_id, decision, argument)
            elif choice == "another approach":
                st.max_tries += 2
                st.approach_hint = argument
            self.store.save_state(st)
            if "id" not in decision:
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
                self._log(order_id, "council",
                          f"The council let {task_id} go. The order goes on without it." if let_go else
                          f"The council chose {choice} for {task_id}.", task_id=task_id,
                          data={"choice": choice, "argument": argument})
            if tripwire:
                self._journal_tripwire(order_id, task_id, tripwire)
            if let_go:
                self._end_lab(order_id, self.graph(order_id).tasks[task_id], argument)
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

    def _journal_tripwire(self, order_id: str, task_id: str, tripwire: str) -> None:
        """A tripwire goes to the journal with its raw text kept under "tripwire" (DESIGN 5.5 B)."""
        self._journal(order_id, task_id, f"Tripwire on {task_id}: {tripwire}", "tripwire", tripwire=tripwire)

    def apply_decision(self, order_id: str, task_id: str, record: dict) -> None:
        """Apply a council decision that is not the spend cap (DESIGN 5.5 B).

        Stores it as the tests entry <task>/decision/<n>, journals the choice and the tripwire, reopens what the
        decision lists, and logs it. The task's own state does not change.
        """
        choice = str(record.get("choice") or "").strip()
        if not choice:
            raise ValueError("A decision needs a choice.")
        argument = str(record.get("argument") or "")
        question = str(record.get("question") or "")
        tripwire = str(record.get("tripwire") or "").strip()
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            n = len(self.store.entries(order_id, "tests", prefix=f"{task_id}/decision/")) + 1
            value = {"question": question, "choice": choice, "argument": argument, "tripwire": tripwire,
                     "council": record.get("id"), "runner_up": str(record.get("runner_up") or "").strip()}
            self.store.put_entry(order_id, "tests", f"{task_id}/decision/{n}", value, author="council")
            self._journal(order_id, task_id, f"Council chose {choice}. {argument}".strip(), "council")
            if tripwire:
                self._journal_tripwire(order_id, task_id, tripwire)
            self._reopen(order_id, task_id, record)
            self._mark(order_id)
            self._log(order_id, "council", f"The council decided for {task_id}: {choice}.", task_id=task_id,
                      data={"choice": choice, "argument": argument})
            self.refresh(order_id)

    def decisions(self, order_id: str, task_id: str) -> list[dict]:
        """Every council decision of a task so far, in order."""
        with self._lock:
            rows = self.store.entries(order_id, "tests", prefix=f"{task_id}/decision/")
            rows.sort(key=lambda e: int(e.key.rsplit("/", 1)[1]))
            return [dict(e.value) for e in rows if isinstance(e.value, dict)]

    def tripwires(self, order_id: str, task_ids) -> dict[str, list[str]]:
        """The raw tripwire texts of each task: from its decisions and its tripwire journal entries, newest last."""
        with self._lock:
            out: dict[str, list[str]] = {}
            for tid in task_ids:
                found: list[tuple[float, str]] = []
                for e in self.store.entries(order_id, "tests", prefix=f"{tid}/decision/"):
                    if isinstance(e.value, dict) and e.value.get("tripwire"):
                        found.append((e.created_at, str(e.value["tripwire"])))
                for e in self.store.entries(order_id, "journal", prefix=f"{tid}/"):
                    if isinstance(e.value, dict) and e.value.get("kind") == "tripwire" and e.value.get("tripwire"):
                        found.append((e.created_at, str(e.value["tripwire"])))
                texts: list[str] = []
                for _, text in sorted(found, key=lambda x: x[0]):
                    if text in texts:
                        texts.remove(text)
                    texts.append(text)
                out[tid] = texts
            return out

    def _runner_up_decision(self, order_id: str, task_id: str) -> tuple[str, dict] | None:
        """The newest decision with a runner-up: of the task, else of its needs, else of their needs (DESIGN 5.5 B)."""
        graph = self.graph(order_id)
        first = list(graph.tasks[task_id].needs)
        tiers = [[task_id], first, [n for t in first for n in graph.tasks[t].needs]]
        for tier in tiers:
            found = []
            for tid in dict.fromkeys(tier):
                for e in self.store.entries(order_id, "tests", prefix=f"{tid}/decision/"):
                    if isinstance(e.value, dict) and e.value.get("runner_up"):
                        found.append((e.created_at, tid, e.value))
            if found:
                _, tid, value = max(found, key=lambda x: x[0])
                return tid, value
        return None

    def runner_up(self, order_id: str, task_id: str) -> dict | None:
        """The runner-up of a task's newest decision: {"task", "question", "runner_up"}, or None."""
        with self._lock:
            found = self._runner_up_decision(order_id, task_id)
            if found is None:
                return None
            tid, value = found
            return {"task": tid, "question": value.get("question", ""), "runner_up": value["runner_up"]}

    def _fallback_hint(self, order_id: str, task_id: str, decision: dict, argument: str) -> str:
        """The next maker's hint for "the fallback": it starts with the runner-up when there is one (DESIGN 5.5 B)."""
        runner = str(decision.get("runner_up") or "").strip()
        if not runner:
            found = self._runner_up_decision(order_id, task_id)
            runner = found[1]["runner_up"] if found is not None else ""
        return f"The fallback is: {runner}. {argument}".rstrip() if runner else argument

    # ───────────────────────── requests become lab tasks ─────────────────────────

    def open_request(self, order_id: str, from_task: str, kind: str, title: str, detail: str,
                     made_by: str | None = None) -> str:
        """Turn a request into a dynamic lab task, or into a link when made_by names a task of the order that makes it
        already (DESIGN §4.8). Returns the request key, e.g. 'Q-24'."""
        with self._lock, self.store.transaction():
            graph = self.graph(order_id)
            requester = graph.tasks[from_task]
            title_key = _title_key(title)
            existing = self.store.entries(order_id, "requests")
            for e in existing:
                if isinstance(e.value, dict) and _title_key(str(e.value.get("title", ""))) == title_key:
                    return e.key
            nums = [int(m.group(1)) for e in existing if (m := re.match(r"^Q-(\d+)$", e.key))]
            nums += [int(r[2:]) for r in self.blueprint.req_ids()]
            nn = max(nums, default=0) + 1
            key = f"Q-{nn:02d}"
            maker = graph.tasks.get(str(made_by or "").strip())
            if maker is not None and maker.id != from_task and maker.kind in ("make", "lab"):
                self._ask_task(order_id, requester, maker, key, {"kind": kind, "title": title, "detail": detail})
                return key
            lab_id = f"lab-q{nn}"
            labs = sum(1 for e in existing if isinstance(e.value, dict) and e.value.get("from_task") == from_task
                       and e.value.get("lab_task"))
            is_lab = requester.kind == "lab"
            full = labs >= LABS_PER_TASK
            noted = is_lab or full
            tools = _LAB_TOOLS.get(kind, ())
            value = {"kind": kind, "title": title, "detail": detail, "from_task": from_task,
                     "status": "noted" if noted else "open", "lab_task": None if noted else lab_id}
            self.store.put_entry(order_id, "requests", key, value, author=from_task)
            if noted:
                msg = (f"{from_task} asked for {title}. It already has {LABS_PER_TASK} lab tasks, so this is only "
                       "noted on the requests page." if full else
                       f"{from_task} asked for {title}. It is noted on the requests page.")
                self._log(order_id, "request", msg, task_id=from_task, data={"request": key})
                return key
            lab = TaskDef(
                id=lab_id,
                name=f"Lab: {title}",
                stage=requester.stage,
                lane=requester.lane,
                flow=requester.flow,
                kind="lab",
                needs=("sign-access",) if kind == "block" and "sign-access" in graph.tasks else (),
                uses=("pick-process",) if kind == "block" and "pick-process" in graph.tasks else (),
                rung="spice" if kind == "block" else requester.rung,
                oracle=("inside a band", "judgment"),
                makes=detail,
                test=f"A checker from another model family confirms the {kind} does what the request asks: {detail}",
                reads=("requests", "journal", "library", "tools"),
                # as in the blueprint: a task that uses a maker tool may change it
                writes=("library", "journal",
                        *(("tools",) if kind == "tool" or self.blueprint.maker_tools & set(tools) else ())),
                tools=tools,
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

    def _ask_task(self, order_id: str, requester: TaskDef, maker: TaskDef, key: str, value: dict) -> None:
        """A request for what another task of the order makes already: the two are linked, and no lab task starts. When
        the other task stands on the one that asked, they would wait for each other: then it is only noted."""
        graph = self.graph(order_id)
        circle = requester.id in graph.before(maker.id)
        self.store.put_entry(order_id, "requests", key,
                             {**value, "from_task": requester.id, "status": "noted" if circle else "planned",
                              "lab_task": None, "tasks": [maker.id]}, author=requester.id)
        st = self.store.get_state(order_id, requester.id)
        if not circle and maker.id not in self._deps(graph, requester.id):
            st.extra_uses.append(maker.id)
            self.store.save_state(st)
            self._graphs.pop(order_id, None)
        self._mark(order_id)
        ask = f"{requester.id} asked for {value['title']}."
        self._log(order_id, "request",
                  f"{ask} {maker.id} makes it from {requester.id}'s own result, so it is noted on the requests page."
                  if circle else f"{ask} {maker.id} makes it, so {requester.id} runs again on what {maker.id} posts.",
                  task_id=requester.id, data={"request": key, "made_by": maker.id})
        self.refresh(order_id)

    def optional(self, order_id: str, task_id: str) -> bool:
        """True for a lab task that a request made and that has not posted yet: no result stands on it, so the order can
        go on without it (DESIGN §4.8). A task of the blueprint is never optional."""
        with self._lock:
            return (self.task_def(order_id, task_id).dynamic
                    and self.store.get_state(order_id, task_id).result_version == 0)

    def _end_lab(self, order_id: str, d: TaskDef, argument: str) -> None:
        """The council lets a requested lab task go. It counts as done, its request says why, and the task that asked
        loses the link and keeps the result it has. Called inside the caller's lock and transaction."""
        st = self.store.get_state(order_id, d.id)
        st.result_version = 1
        st.status, st.step = Status.READY, Step.READY       # refresh derives DONE
        st.lease = st.lease_expires = st.progress = st.approach_hint = None
        st.stale = st.restart = st.run_open = False
        st.reopened, st.reopened_read, st.errors = [], 0, 0
        self.store.save_state(st)
        for other in self.store.list_states(order_id):
            if d.id in other.extra_uses:
                other.extra_uses.remove(d.id)
                other.inputs.pop(d.id, None)
                other.claim_inputs.pop(d.id, None)
                self.store.save_state(other)
        self._graphs.pop(order_id, None)
        self.store.put_entry(order_id, self._default_page(d), f"{d.id}/summary",
                             f"Not made. The council let this request go: {argument}", author=d.id)
        for key in d.req:
            e = self.store.latest(order_id, "requests", key)
            if e is not None and isinstance(e.value, dict):
                self.store.put_entry(order_id, "requests", key, {**e.value, "status": "noted", "let_go": argument},
                                     author="council")

    def asked_for(self, order_id: str, task_id: str) -> list[str]:
        """What a task asked for, one line each, oldest first: "Q-24: <title> (<the task that makes it>, <its status
        now>)", "(noted)" for a request nobody works on, or why the council let it go."""
        with self._lock:
            mine = [e for e in self.store.entries(order_id, "requests")
                    if isinstance(e.value, dict) and e.value.get("from_task") == task_id]
            mine.sort(key=lambda e: _request_number(e.key))
            lines = []
            for e in mine:
                title = e.value.get("title", "")
                maker = e.value.get("lab_task") or next(iter(e.value.get("tasks") or []), None)
                if e.value.get("let_go") is not None:
                    lines.append(f"{e.key}: {title} (the council let it go: {e.value['let_go']})")
                elif maker is None or e.value.get("status") == "noted":
                    lines.append(f"{e.key}: {title} (noted)")
                else:
                    lines.append(f"{e.key}: {title} ({maker}, {self.state(order_id, maker).status.value})")
            return lines

    def _journal(self, order_id: str, task_id: str, text: str, kind: str = "finding",
                 rerun: str | None = None, tripwire: str | None = None) -> Entry:
        """One journal entry per text: the same text merges and counts up (DESIGN §3.1)."""
        digest = hashlib.sha1(f"{kind}\n{text}".encode("utf-8")).hexdigest()[:10]
        key = f"{task_id}/{digest}"
        prev = self.store.latest(order_id, "journal", key)
        count = (prev.value.get("count", 1) + 1) if prev is not None else 1
        st = self.store.get_state(order_id, task_id)
        value = {"text": text, "kind": kind, "count": count, "try": st.tries}
        if rerun:
            value["rerun"] = rerun
        if tripwire is not None:
            value["tripwire"] = tripwire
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

    def _need_files(self, order_id: str, need: str) -> list[dict]:
        """The artifacts of a need as [{"task","name","sha256"}]: none when it has no home page or no files."""
        graph = self.graph(order_id)
        home = self._default_page(graph.tasks[need])
        e = self.store.latest(order_id, home, f"{need}/artifacts") if home else None
        if e is None or not isinstance(e.value, dict):
            return []
        return [{"task": need, "name": f["name"], "sha256": f["sha256"]} for f in e.value.get("files", [])]

    def _need_numbers(self, order_id: str, need: str) -> list[dict]:
        """The numbers a task posted, as [{"name","value","unit","rung"}] (its own keys only)."""
        graph = self.graph(order_id)
        out = []
        for page in graph.tasks[need].writes:
            if page == "journal":
                continue
            for e in self.store.entries(order_id, page, author=need):
                name = e.key[len(need) + 1:] if e.key.startswith(f"{need}/") else ""
                if name and name not in RESERVED_NAMES and "/" not in name:
                    out.append({"name": name, "value": e.value, "unit": e.unit, "rung": e.rung})
        return out

    def covers(self, order_id: str, task_id: str) -> list[dict]:
        """What a signature of this task covers: each need's version, summary, numbers and files (DESIGN 5.5 P)."""
        with self._lock:
            self.refresh(order_id)
            graph = self.graph(order_id)
            states = self._states(order_id)
            out = []
            for need in graph.tasks[task_id].needs:
                home = self._default_page(graph.tasks[need])
                summ = self.store.latest(order_id, home, f"{need}/summary") if home else None
                decided = self.decisions(order_id, need)
                newest = decided[-1] if decided else None
                out.append({"task": need, "name": graph.tasks[need].name,
                            "version": states[need].result_version, "decisions": len(decided),
                            "summary": summ.value if summ is not None else "",
                            "numbers": self._need_numbers(order_id, need),
                            "files": self._need_files(order_id, need),
                            "decision": ({k: newest.get(k) for k in ("question", "choice", "argument", "tripwire")}
                                         if newest is not None else None)})
            return out

    def sign(self, order_id: str, task_id: str, signer: str, note: str = "",
             seen: dict[str, int] | None = None, seen_decisions: dict[str, int] | None = None) -> None:
        """A person signs a person task, once its inputs are done (DESIGN §4.9). The signer's name is required.
        `seen` is {need: version} and `seen_decisions` {need: number of council decisions} as the person read them;
        None skips the check (DESIGN 5.5 P)."""
        signer = (signer or "").strip()
        if not signer:
            raise ValueError("A signature needs a name.")
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            graph = self.graph(order_id)
            d = graph.tasks[task_id]
            st = self.store.get_state(order_id, task_id)
            if d.kind != "person":
                raise ValueError(f"{task_id} is not a person task. Only a person signs.")
            if st.status is not Status.PERSON:
                states = self._states(order_id)
                open_lock = all(states[n].result_version >= 1 for n in d.needs)
                for n in self._moving(graph, states, task_id) if open_lock and st.status is Status.BLOCKED else []:
                    raise ValueError(f"{n} is rerunning. Sign once it posts again." if states[n].result_version
                                     else f"{n} has not posted yet. Sign once it has.")
                raise ValueError(f"{task_id} is not waiting for a signature.")
            covers = self._current_versions(order_id, task_id)
            if seen is not None:
                # the person signs what they read: a need posted again since then stops the signature
                for n in d.needs:
                    if seen.get(n) != covers.get(n):
                        raise ValueError(f"{n} was posted again while you were reading. "
                                         "Look at what changed, then sign.")
            if seen_decisions is not None:
                for n in d.needs:
                    if seen_decisions.get(n) != len(self.decisions(order_id, n)):
                        raise ValueError(f"The council decided again about {n} while you were reading. "
                                         "Read its decision, then sign.")
            files = [f for n in d.needs for f in self._need_files(order_id, n)]
            prev = self.store.latest(order_id, "orders", f"{task_id}/signature")
            prev_v = prev.value if prev is not None and isinstance(prev.value, dict) else {}
            same = (prev is not None and prev_v.get("covers") == covers and prev_v.get("signer") == signer)
            self.store.put_entry(order_id, "orders", f"{task_id}/signature",
                                 {"signer": signer, "note": note, "signed_at": time.time(), "covers": covers,
                                  "files": files},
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

    def _signed_files(self, order_id: str, task_id: str) -> list[dict]:
        """The files a person signed for this outside task: [{"task","name","sha256"}] from its signatures."""
        graph = self.graph(order_id)
        out: list[dict] = []
        for need in graph.tasks[task_id].needs:
            if graph.tasks[need].kind != "person":
                continue
            e = self.store.latest(order_id, "orders", f"{need}/signature")
            if e is not None and isinstance(e.value, dict):
                out.extend(e.value.get("files") or [])
        return out

    def _checksums_shown(self, order_id: str, task_id: str, checksums: str | None, none_shown: bool) -> str:
        """Check the checksums the foundry shows against the signed files (DESIGN 5.5 P). Returns what was found.

        Every 64-digit hex string in the text is one checksum. Each must be a signed file's, and each signed layout
        file must have one. ValueError in plain words when not.
        """
        shown = [h.lower() for h in re.findall(r"\b[0-9a-fA-F]{64}\b", checksums or "")]
        if not shown:
            if none_shown:
                return "the foundry showed none"
            raise ValueError("Paste the checksums the foundry shows, or say that it shows none.")
        signed = self._signed_files(order_id, task_id)
        signed_sha = {f["sha256"] for f in signed}
        for h in shown:
            if h not in signed_sha:
                raise ValueError(f"The foundry holds a file that was not signed: {h[:12]}…")
        for f in signed:
            if Path(f["name"]).suffix.lower() in LAYOUT_SUFFIXES and f["sha256"] not in shown:
                raise ValueError(f"The foundry shows no checksum for {f['name']}.")
        return "all equal the signed ones"

    def foundry_result(self, order_id: str, task_id: str, accepted: bool, report: str,
                       checksums: str | None = None, none_shown: bool = False) -> None:
        """The foundry's answer. Accepted posts; rejected reopens finish-gdsii and the outside task's needs.

        On the manual foundry an accepted answer is checked against the signed checksums first (ValueError if not).
        """
        with self._lock, self.store.transaction():
            self.refresh(order_id)
            st = self.store.get_state(order_id, task_id)
            if st.status is not Status.ACTIVE or st.lease != FOUNDRY_LEASE:
                raise ValueError(f"{task_id} is not at the foundry.")
            graph = self.graph(order_id)
            shown = None
            if accepted and self.order_settings(order_id).foundry == "manual":
                shown = self._checksums_shown(order_id, task_id, checksums, none_shown)
            self._close_foundry_attempt(order_id, accepted, report)
            self._mark(order_id)
            if accepted:
                value = {"accepted": True, "report": report}
                if shown is not None:
                    value["checksums"] = shown
                _, wrote = self.store.put_entry(order_id, "orders", f"{task_id}/accepted", value, author=task_id,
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
            why = {"by": task_id, "question": "The foundry rejected the files.", "choice": "", "argument": report,
                   "ruler": None}
            for tid in dict.fromkeys(["finish-gdsii", *graph.tasks[task_id].needs]):
                self._reopen_one(order_id, self.store.get_state(order_id, tid), why)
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
                    "errors": st.errors,
                    "councils": st.councils,
                    "last_outcome": st.last_outcome,
                    "failed": st.last_outcome == "fail",
                    "dynamic": d.dynamic,
                    "note": st.note,
                }
                if d.kind in ("person", "outside") and st.status is Status.BLOCKED:
                    tasks[tid]["waits_for"] = self._moving(graph, states, tid)
                if st.reopened:
                    tasks[tid]["reopened"] = st.reopened
                if st.status is Status.PERSON:
                    waiting.append({"task": tid, "kind": "sign", "label": d.sign or "Sign"})
                elif st.status is Status.ACTIVE and st.lease == FOUNDRY_LEASE:
                    waiting.append({"task": tid, "kind": "foundry", "label": "Record the foundry's answer"})
            ready = [tid for tid in graph.rank if states[tid].status is Status.READY]
            leases = [{"loop": st.lease, "task": tid, "step": st.step.value, "progress": st.progress,
                       "since": st.updated_at}
                      for tid, st in states.items() if st.status is Status.ACTIVE and st.lease]
            events = [asdict(e) for e in self.store.events(order_id, after_id=after_event, limit=200, newest=True)]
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
                "live": Settings.from_dict(order["settings"]).live(),
                "order_cap_usd": Settings.from_dict(order["settings"]).order_cap_usd,
                "hold": self.holding(order_id),
                "finished": order["status"] == OrderStatus.FINISHED.value,
                "finish_text": (self.finish_text(order_id)
                                if order["status"] == OrderStatus.FINISHED.value else None),
                "stages": self.stage_money(order_id),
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
