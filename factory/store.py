"""SQLite storage for the factory (DESIGN.md §3.2). One connection, guarded by one RLock.

Every public method holds the lock. Write methods run inside `transaction()`, so each is atomic on its
own and also composes inside an outer `with store.transaction():` block.
"""
from __future__ import annotations

import json
import sqlite3
import threading
import time
from contextlib import contextmanager
from enum import Enum
from pathlib import Path
from typing import Iterator

from factory.contracts import Attempt, Entry, Event, OrderStatus, TaskDef, TaskState

_SCHEMA = """
CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY,
    name TEXT,
    status TEXT,
    form TEXT,
    settings TEXT,
    created_at REAL,
    finished_at REAL,
    note TEXT
);
CREATE TABLE IF NOT EXISTS order_tasks (
    order_id TEXT,
    task_id TEXT,
    seq INTEGER,
    def TEXT,
    dynamic INTEGER,
    PRIMARY KEY (order_id, task_id)
);
CREATE TABLE IF NOT EXISTS task_states (
    order_id TEXT,
    task_id TEXT,
    state TEXT,
    PRIMARY KEY (order_id, task_id)
);
CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    order_id TEXT,
    page TEXT,
    key TEXT,
    version INTEGER,
    value TEXT,
    author TEXT,
    rung TEXT,
    unit TEXT,
    attempt_id INTEGER,
    inputs TEXT,
    hidden INTEGER,
    created_at REAL,
    UNIQUE (order_id, page, key, version)
);
CREATE TABLE IF NOT EXISTS attempts (
    id INTEGER PRIMARY KEY,
    order_id TEXT,
    task_id TEXT,
    try_n INTEGER,
    approach INTEGER,
    role TEXT,
    workdir TEXT,
    started_at REAL,
    ended_at REAL,
    outcome TEXT,
    cost_usd REAL,
    summary TEXT
);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY,
    order_id TEXT,
    ts REAL,
    kind TEXT,
    task_id TEXT,
    loop TEXT,
    message TEXT,
    data TEXT
);
CREATE TABLE IF NOT EXISTS council (
    id INTEGER PRIMARY KEY,
    order_id TEXT,
    task_id TEXT,
    created_at REAL,
    record TEXT
);
CREATE TABLE IF NOT EXISTS settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    data TEXT
);
CREATE INDEX IF NOT EXISTS entries_by_key ON entries (order_id, page, key);
CREATE INDEX IF NOT EXISTS events_by_order ON events (order_id, id);
CREATE INDEX IF NOT EXISTS attempts_by_task ON attempts (order_id, task_id);
CREATE INDEX IF NOT EXISTS council_by_task ON council (order_id, task_id);
"""

_ORDER_UPDATABLE = ("status", "settings", "finished_at", "note", "name", "form")


def _dump(value) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False)


def _like_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def _enum_value(v):
    return v.value if isinstance(v, Enum) else v


def _order_row(r: sqlite3.Row) -> dict:
    return {
        "id": r["id"],
        "name": r["name"],
        "status": r["status"],
        "form": json.loads(r["form"]) if r["form"] is not None else None,
        "settings": json.loads(r["settings"]) if r["settings"] is not None else None,
        "created_at": r["created_at"],
        "finished_at": r["finished_at"],
        "note": r["note"],
    }


def _entry(r: sqlite3.Row) -> Entry:
    return Entry(
        order_id=r["order_id"],
        page=r["page"],
        key=r["key"],
        version=r["version"],
        value=json.loads(r["value"]),
        author=r["author"],
        rung=r["rung"],
        unit=r["unit"],
        attempt_id=r["attempt_id"],
        inputs=json.loads(r["inputs"]) if r["inputs"] else [],
        hidden=bool(r["hidden"]),
        created_at=r["created_at"],
        id=r["id"],
    )


def _attempt(r: sqlite3.Row) -> Attempt:
    return Attempt(
        order_id=r["order_id"],
        task_id=r["task_id"],
        try_n=r["try_n"],
        approach=r["approach"],
        role=r["role"],
        workdir=r["workdir"],
        started_at=r["started_at"],
        ended_at=r["ended_at"],
        outcome=r["outcome"],
        cost_usd=r["cost_usd"],
        summary=r["summary"],
        id=r["id"],
    )


def _event(r: sqlite3.Row) -> Event:
    return Event(
        order_id=r["order_id"],
        kind=r["kind"],
        message=r["message"],
        task_id=r["task_id"],
        loop=r["loop"],
        data=json.loads(r["data"]) if r["data"] else {},
        ts=r["ts"],
        id=r["id"],
    )


class Store:
    """The factory's SQLite database. Pass ":memory:" for a throwaway database."""

    def __init__(self, path: Path | str):
        self._lock = threading.RLock()
        self._depth = 0
        self._path = str(path)
        if self._path != ":memory:":
            Path(self._path).parent.mkdir(parents=True, exist_ok=True)
        self._conn = sqlite3.connect(
            self._path, check_same_thread=False, isolation_level=None)
        self._conn.row_factory = sqlite3.Row
        self._conn.execute("PRAGMA journal_mode=WAL")
        self._conn.execute("PRAGMA synchronous=NORMAL")   # with WAL: a power cut can lose the last writes, never the file
        self._conn.execute("PRAGMA foreign_keys=ON")
        self._conn.execute("PRAGMA busy_timeout=5000")
        with self._lock:
            self._conn.executescript(_SCHEMA)

    def close(self) -> None:
        with self._lock:
            self._conn.close()

    # ───────────────────────── transactions ─────────────────────────

    @contextmanager
    def transaction(self) -> Iterator["Store"]:
        """Outermost call: BEGIN IMMEDIATE ... COMMIT (ROLLBACK on error).
        Nested call: a SAVEPOINT inside the outer transaction, so a failing inner block undoes only its own writes."""
        with self._lock:
            outer = self._depth == 0
            if outer:
                self._conn.execute("BEGIN IMMEDIATE")
                sp = None
            else:
                sp = f"sp_{self._depth}"
                self._conn.execute(f"SAVEPOINT {sp}")
            self._depth += 1
            try:
                yield self
            except BaseException:
                self._depth -= 1
                if outer:
                    self._conn.execute("ROLLBACK")
                else:
                    self._conn.execute(f"ROLLBACK TO {sp}")
                    self._conn.execute(f"RELEASE {sp}")
                raise
            else:
                self._depth -= 1
                if outer:
                    self._conn.execute("COMMIT")
                else:
                    self._conn.execute(f"RELEASE {sp}")

    # ───────────────────────── orders ─────────────────────────

    def create_order(self, order_id: str, name: str, form: dict, settings: dict, tasks: list[TaskDef]) -> None:
        with self.transaction():
            self._conn.execute(
                "INSERT INTO orders (id, name, status, form, settings, created_at, finished_at, note)"
                " VALUES (?, ?, ?, ?, ?, ?, NULL, '')",
                (order_id, name, OrderStatus.RUNNING.value, _dump(form), _dump(settings), time.time()))
            for seq, task in enumerate(tasks):
                self._conn.execute(
                    "INSERT INTO order_tasks (order_id, task_id, seq, def, dynamic) VALUES (?, ?, ?, ?, 0)",
                    (order_id, task.id, seq, _dump(task.to_dict())))

    def get_order(self, order_id: str) -> dict | None:
        with self._lock:
            r = self._conn.execute("SELECT * FROM orders WHERE id = ?", (order_id,)).fetchone()
            return _order_row(r) if r else None

    def list_orders(self) -> list[dict]:
        with self._lock:
            rows = self._conn.execute("SELECT * FROM orders ORDER BY created_at DESC, id DESC").fetchall()
            return [_order_row(r) for r in rows]

    def update_order(self, order_id: str, **fields) -> None:
        bad = set(fields) - set(_ORDER_UPDATABLE)
        if bad:
            raise ValueError(f"update_order cannot change {sorted(bad)}")
        if not fields:
            return
        assignments, args = [], []
        for k, v in fields.items():
            v = _enum_value(v)
            if k in ("settings", "form"):
                v = _dump(v)
            assignments.append(f"{k} = ?")
            args.append(v)
        args.append(order_id)
        with self.transaction():
            cur = self._conn.execute(f"UPDATE orders SET {', '.join(assignments)} WHERE id = ?", args)
            if cur.rowcount == 0:
                raise KeyError(order_id)

    def next_order_number(self) -> int:
        with self._lock:
            return self._conn.execute("SELECT COUNT(*) FROM orders").fetchone()[0] + 1

    # ───────────────────────── order tasks ─────────────────────────

    def order_tasks(self, order_id: str) -> list[TaskDef]:
        with self._lock:
            rows = self._conn.execute(
                "SELECT def FROM order_tasks WHERE order_id = ? ORDER BY seq", (order_id,)).fetchall()
            return [TaskDef.from_dict(json.loads(r["def"])) for r in rows]

    def add_order_task(self, order_id: str, task: TaskDef) -> None:
        with self.transaction():
            row = self._conn.execute(
                "SELECT MAX(seq) FROM order_tasks WHERE order_id = ?", (order_id,)).fetchone()
            seq = 0 if row[0] is None else row[0] + 1
            self._conn.execute(
                "INSERT INTO order_tasks (order_id, task_id, seq, def, dynamic) VALUES (?, ?, ?, ?, ?)",
                (order_id, task.id, seq, _dump(task.to_dict()), int(task.dynamic)))

    def update_order_task(self, order_id: str, task: TaskDef) -> None:
        """Change the order's own copy of a task. KeyError when the order has no such task."""
        with self.transaction():
            done = self._conn.execute("UPDATE order_tasks SET def = ? WHERE order_id = ? AND task_id = ?",
                                      (_dump(task.to_dict()), order_id, task.id))
            if not done.rowcount:
                raise KeyError(task.id)

    # ───────────────────────── task states ─────────────────────────

    def get_state(self, order_id: str, task_id: str) -> TaskState:
        with self._lock:
            r = self._conn.execute(
                "SELECT state FROM task_states WHERE order_id = ? AND task_id = ?",
                (order_id, task_id)).fetchone()
            if r is None:
                raise KeyError((order_id, task_id))
            return TaskState.from_dict(json.loads(r["state"]))

    def list_states(self, order_id: str) -> list[TaskState]:
        with self._lock:
            rows = self._conn.execute(
                "SELECT s.state FROM task_states s"
                " LEFT JOIN order_tasks t ON t.order_id = s.order_id AND t.task_id = s.task_id"
                " WHERE s.order_id = ? ORDER BY COALESCE(t.seq, 1000000000), s.task_id",
                (order_id,)).fetchall()
            return [TaskState.from_dict(json.loads(r["state"])) for r in rows]

    def save_state(self, state: TaskState) -> None:
        state.updated_at = time.time()
        with self.transaction():
            self._conn.execute(
                "INSERT OR REPLACE INTO task_states (order_id, task_id, state) VALUES (?, ?, ?)",
                (state.order_id, state.task_id, _dump(state.to_dict())))

    # ───────────────────────── entries (the pages) ─────────────────────────

    def put_entry(self, order_id: str, page: str, key: str, value, *, author: str,
                  rung: str | None = None, unit: str | None = None, attempt_id: int | None = None,
                  inputs=(), hidden: bool = False) -> tuple[Entry, bool]:
        """Write a new version unless the value, rung and unit all equal the latest version's (DESIGN §3.1).

        The same value re-proven at a higher rung is a new version carrying the new rung. inputs, attempt and
        hidden do not decide whether a version is new. Hidden versions count here: versions never reuse a number.
        The same value confirmed on newer inputs keeps its version, and its provenance becomes those inputs.
        """
        new_json = _dump(value)
        with self.transaction():
            latest = self._latest_row(order_id, page, key)
            if (latest is not None and latest["value"] == new_json
                    and latest["rung"] == rung and latest["unit"] == unit):
                stood_on = _dump(list(inputs))
                if inputs and latest["inputs"] != stood_on:
                    self._conn.execute("UPDATE entries SET inputs = ? WHERE id = ?", (stood_on, latest["id"]))
                    latest = self._latest_row(order_id, page, key)
                return _entry(latest), False
            version = 1 if latest is None else latest["version"] + 1
            now = time.time()
            cur = self._conn.execute(
                "INSERT INTO entries (order_id, page, key, version, value, author, rung, unit, attempt_id,"
                " inputs, hidden, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (order_id, page, key, version, new_json, author, rung, unit, attempt_id,
                 _dump(list(inputs)), int(hidden), now))
            entry = Entry(order_id=order_id, page=page, key=key, version=version, value=value,
                          author=author, rung=rung, unit=unit, attempt_id=attempt_id,
                          inputs=list(inputs), hidden=hidden, created_at=now, id=cur.lastrowid)
            return entry, True

    def _latest_row(self, order_id: str, page: str, key: str) -> sqlite3.Row | None:
        return self._conn.execute(
            "SELECT * FROM entries WHERE order_id = ? AND page = ? AND key = ? ORDER BY version DESC LIMIT 1",
            (order_id, page, key)).fetchone()

    def latest(self, order_id: str, page: str, key: str, include_hidden: bool = False) -> Entry | None:
        """The newest version. None if there is none, or if it is hidden and include_hidden is False."""
        with self._lock:
            r = self._latest_row(order_id, page, key)
            if r is None or (r["hidden"] and not include_hidden):
                return None
            return _entry(r)

    def history(self, order_id: str, page: str, key: str, include_hidden: bool = False) -> list[Entry]:
        """Every version, oldest first. Hidden versions are left out unless include_hidden is True."""
        sql = "SELECT * FROM entries WHERE order_id = ? AND page = ? AND key = ?"
        if not include_hidden:
            sql += " AND hidden = 0"
        sql += " ORDER BY version"
        with self._lock:
            rows = self._conn.execute(sql, (order_id, page, key)).fetchall()
            return [_entry(r) for r in rows]

    def entries(self, order_id: str, page: str, *, prefix: str | None = None, author: str | None = None,
                include_hidden: bool = False, latest_only: bool = True) -> list[Entry]:
        """latest_only picks the newest version of each key first; prefix and author then filter those rows."""
        sql = ["SELECT e.* FROM entries e WHERE e.order_id = ? AND e.page = ?"]
        args: list = [order_id, page]
        if latest_only:
            sql.append("AND e.version = (SELECT MAX(x.version) FROM entries x"
                       " WHERE x.order_id = e.order_id AND x.page = e.page AND x.key = e.key)")
        if prefix is not None:
            sql.append("AND e.key LIKE ? ESCAPE '\\'")
            args.append(_like_escape(prefix) + "%")
        if author is not None:
            sql.append("AND e.author = ?")
            args.append(author)
        if not include_hidden:
            sql.append("AND e.hidden = 0")
        sql.append("ORDER BY e.key, e.version")
        with self._lock:
            rows = self._conn.execute(" ".join(sql), args).fetchall()
            return [_entry(r) for r in rows]

    def canaries(self, order_id: str) -> list[str]:
        """The canary of every hidden test of the order, older versions too. Read inside SQLite: the tests are long."""
        with self._lock:
            rows = self._conn.execute(
                "SELECT DISTINCT json_extract(value, '$.canary') AS canary FROM entries"
                " WHERE order_id = ? AND page = 'tests' AND hidden = 1 AND json_type(value, '$.canary') = 'text'",
                (order_id,)).fetchall()
            return [r["canary"] for r in rows if r["canary"]]

    # ───────────────────────── attempts ─────────────────────────

    def start_attempt(self, attempt: Attempt) -> int:
        with self.transaction():
            cur = self._conn.execute(
                "INSERT INTO attempts (order_id, task_id, try_n, approach, role, workdir, started_at, ended_at,"
                " outcome, cost_usd, summary) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (attempt.order_id, attempt.task_id, attempt.try_n, attempt.approach, attempt.role,
                 attempt.workdir, attempt.started_at, attempt.ended_at, attempt.outcome,
                 attempt.cost_usd, attempt.summary))
            return cur.lastrowid

    def finish_attempt(self, attempt_id: int, outcome: str, cost_usd: float, summary: str) -> None:
        with self.transaction():
            cur = self._conn.execute(
                "UPDATE attempts SET outcome = ?, cost_usd = ?, summary = ?, ended_at = ? WHERE id = ?",
                (outcome, cost_usd, summary, time.time(), attempt_id))
            if cur.rowcount == 0:
                raise KeyError(attempt_id)

    def attempts(self, order_id: str, task_id: str | None = None) -> list[Attempt]:
        sql = "SELECT * FROM attempts WHERE order_id = ?"
        args: list = [order_id]
        if task_id is not None:
            sql += " AND task_id = ?"
            args.append(task_id)
        sql += " ORDER BY started_at, id"
        with self._lock:
            return [_attempt(r) for r in self._conn.execute(sql, args).fetchall()]

    def get_attempt(self, attempt_id: int) -> Attempt | None:
        with self._lock:
            r = self._conn.execute("SELECT * FROM attempts WHERE id = ?", (attempt_id,)).fetchone()
            return _attempt(r) if r else None

    # ───────────────────────── events ─────────────────────────

    def add_event(self, event: Event) -> int:
        with self.transaction():
            cur = self._conn.execute(
                "INSERT INTO events (order_id, ts, kind, task_id, loop, message, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
                (event.order_id, event.ts, event.kind, event.task_id, event.loop, event.message,
                 _dump(event.data)))
            return cur.lastrowid

    def events(self, order_id: str, after_id: int = 0, limit: int = 200, newest: bool = False) -> list[Event]:
        """Events after after_id, oldest first. When there are more than limit: the first ones, or the newest ones."""
        with self._lock:
            rows = self._conn.execute(
                f"SELECT * FROM events WHERE order_id = ? AND id > ? ORDER BY id {'DESC' if newest else 'ASC'} LIMIT ?",
                (order_id, after_id, limit)).fetchall()
            return [_event(r) for r in (reversed(rows) if newest else rows)]

    def last_event_id(self, order_id: str) -> int:
        with self._lock:
            r = self._conn.execute("SELECT MAX(id) FROM events WHERE order_id = ?", (order_id,)).fetchone()
            return r[0] or 0

    # ───────────────────────── council ─────────────────────────

    def add_council(self, order_id: str, task_id: str, record: dict) -> int:
        with self.transaction():
            cur = self._conn.execute(
                "INSERT INTO council (order_id, task_id, created_at, record) VALUES (?, ?, ?, ?)",
                (order_id, task_id, time.time(), _dump(record)))
            return cur.lastrowid

    def council(self, order_id: str, task_id: str | None = None) -> list[dict]:
        sql = "SELECT * FROM council WHERE order_id = ?"
        args: list = [order_id]
        if task_id is not None:
            sql += " AND task_id = ?"
            args.append(task_id)
        sql += " ORDER BY created_at, id"
        with self._lock:
            out = []
            for r in self._conn.execute(sql, args).fetchall():
                d = json.loads(r["record"])
                d.update({"id": r["id"], "task_id": r["task_id"], "created_at": r["created_at"]})
                out.append(d)
            return out

    # ───────────────────────── settings ─────────────────────────

    def get_settings(self) -> dict | None:
        with self._lock:
            r = self._conn.execute("SELECT data FROM settings WHERE id = 1").fetchone()
            return json.loads(r["data"]) if r else None

    def put_settings(self, d: dict) -> None:
        with self.transaction():
            self._conn.execute("INSERT OR REPLACE INTO settings (id, data) VALUES (1, ?)", (_dump(d),))
