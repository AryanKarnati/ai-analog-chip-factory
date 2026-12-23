//! SQLite storage for the factory (DESIGN.md §3.2). One connection, guarded by one lock that a thread may take again.

use crate::contracts::{Attempt, Entry, Event, OrderRow, OrderStatus, TaskDef, TaskState};
use crate::py::{dumps_store, loads};
use crate::util::now;
use crate::{Error, Result};
use parking_lot::{ReentrantMutex, ReentrantMutexGuard};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Params, Row, params, params_from_iter};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::path::Path;

/// The factory's database. `Store::memory()` is a throwaway one.
pub struct Store {
    inner: ReentrantMutex<Inner>,
}

struct Inner {
    conn: Connection,
    /// how many transactions are open inside each other
    depth: Cell<u32>,
}

/// Where the database stands: equal stamps mean that nothing was written in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// how many rows this program has written
    pub own: u64,
    /// changes when another program writes, such as `./run.sh sign` while the website runs
    pub others: i64,
}

/// Holds the store's lock. The engine uses it as its own lock, so the two can never wait for each other.
pub struct Guard<'a>(#[allow(dead_code)] ReentrantMutexGuard<'a, Inner>);

/// The fields to change on an order. None leaves a field as it is.
#[derive(Debug, Clone, Default)]
pub struct OrderUpdate {
    pub status: Option<OrderStatus>,
    pub settings: Option<Value>,
    pub finished_at: Option<Option<f64>>,
    pub note: Option<String>,
    pub name: Option<String>,
    pub form: Option<Value>,
}

/// What `put_entry` writes besides the value. `Put::by("person")` fills in the rest.
#[derive(Debug, Clone, Default)]
pub struct Put<'a> {
    pub author: &'a str,
    pub rung: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub attempt_id: Option<i64>,
    pub inputs: &'a [Value],
    pub hidden: bool,
}
impl<'a> Put<'a> {
    pub fn by(author: &'a str) -> Put<'a> {
        Put { author, ..Default::default() }
    }
}

/// Which entries of a page to read. The default: the newest version of every key, hidden ones left out.
#[derive(Debug, Clone, Default)]
pub struct Find<'a> {
    pub prefix: Option<&'a str>,
    pub author: Option<&'a str>,
    pub include_hidden: bool,
    /// every version, not only the newest one of each key
    pub all_versions: bool,
}

const PRAGMAS: &str = "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; \
    PRAGMA cache_size=-2000;";

/// While another program writes, this one asks again every few milliseconds, for 15 seconds or a little more. SQLite's own wait asks
/// ten times a second, and can miss the short gaps between the writes of a busy factory for seconds.
fn ask_again(tries: i32) -> bool {
    std::thread::sleep(std::time::Duration::from_millis(3));
    tries < 5000
}

const SCHEMA: &str = "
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
";

impl Store {
    /// Opens (or makes) the database file, with its folder. WAL, NORMAL sync, a small page cache.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Store::setup(Connection::open(path)?)
    }

    pub fn memory() -> Result<Store> {
        Store::setup(Connection::open_in_memory()?)
    }

    fn setup(mut conn: Connection) -> Result<Store> {
        conn.busy_handler(Some(ask_again))?;
        // with WAL: a power cut can lose the last writes, never the file
        conn.execute_batch(PRAGMAS)?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store { inner: ReentrantMutex::new(Inner { conn, depth: Cell::new(0) }) })
    }

    /// Take the lock for longer than one call. The same thread may take it again.
    pub fn lock(&self) -> Guard<'_> {
        Guard(self.inner.lock())
    }

    /// Cheap (a few microseconds), so that whoever waits for a change need not read everything again and again.
    pub fn stamp(&self) -> Result<Stamp> {
        let inner = self.inner.lock();
        let others = inner.conn.prepare_cached("PRAGMA data_version")?.query_row([], |r| r.get(0))?;
        Ok(Stamp { own: inner.conn.total_changes(), others })
    }

    /// Outermost call: BEGIN IMMEDIATE ... COMMIT (ROLLBACK on error or panic). A nested call is a SAVEPOINT, so a
    /// failing inner block undoes only its own writes. Holds the lock throughout.
    pub fn transaction<T, E: From<Error>>(&self, work: impl FnOnce() -> std::result::Result<T, E>) -> std::result::Result<T, E> {
        let guard = self.inner.lock();
        let frame = Frame::open(&guard).map_err(E::from)?;
        let value = work()?;
        frame.commit().map_err(E::from)?;
        Ok(value)
    }

    // orders
    pub fn create_order(&self, order_id: &str, name: &str, form: &Value, settings: &Value, tasks: &[TaskDef]) -> Result<()> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            inner.conn.prepare_cached(
                "INSERT INTO orders (id, name, status, form, settings, created_at, finished_at, note)
                 VALUES (?, ?, ?, ?, ?, ?, NULL, '')",
            )?
            .execute(params![order_id, name, OrderStatus::Running.as_str(), dumps_store(form), dumps_store(settings), now()])?;
            for (seq, task) in tasks.iter().enumerate() {
                inner.conn.prepare_cached(
                    "INSERT INTO order_tasks (order_id, task_id, seq, def, dynamic) VALUES (?, ?, ?, ?, 0)",
                )?
                .execute(params![order_id, task.id, seq as i64, dumps_store(&task.to_value())])?;
            }
            Ok(())
        })
    }

    pub fn get_order(&self, order_id: &str) -> Result<Option<OrderRow>> {
        let inner = self.inner.lock();
        query_one(&inner.conn, "SELECT * FROM orders WHERE id = ?", params![order_id], order_row)
    }

    pub fn list_orders(&self) -> Result<Vec<OrderRow>> {
        let inner = self.inner.lock();
        query_rows(&inner.conn, "SELECT * FROM orders ORDER BY created_at DESC, id DESC", [], order_row)
    }

    /// Only the fields that are Some change. An update with nothing set does nothing. NotFound when the order is missing.
    pub fn update_order(&self, order_id: &str, change: OrderUpdate) -> Result<()> {
        let mut sets: Vec<&str> = Vec::new();
        let mut args: Vec<Sql> = Vec::new();
        if let Some(status) = change.status {
            sets.push("status = ?");
            args.push(text(status.as_str()));
        }
        if let Some(settings) = &change.settings {
            sets.push("settings = ?");
            args.push(text(&dumps_store(settings)));
        }
        if let Some(finished_at) = change.finished_at {
            sets.push("finished_at = ?");
            args.push(finished_at.map_or(Sql::Null, |t| Sql::Real(finite(t))));
        }
        if let Some(note) = &change.note {
            sets.push("note = ?");
            args.push(text(note));
        }
        if let Some(name) = &change.name {
            sets.push("name = ?");
            args.push(text(name));
        }
        if let Some(form) = &change.form {
            sets.push("form = ?");
            args.push(text(&dumps_store(form)));
        }
        if sets.is_empty() {
            return Ok(());
        }
        args.push(text(order_id));
        let sql = format!("UPDATE orders SET {} WHERE id = ?", sets.join(", "));
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            let changed = inner.conn.prepare_cached(&sql)?.execute(params_from_iter(args.iter()))?;
            if changed == 0 {
                return Err(Error::not_found(order_id));
            }
            Ok(())
        })
    }

    pub fn next_order_number(&self) -> Result<i64> {
        let inner = self.inner.lock();
        let count = query_one(&inner.conn, "SELECT COUNT(*) FROM orders", [], |r| Ok(r.get::<_, i64>(0)?))?;
        Ok(count.unwrap_or(0) + 1)
    }

    // order tasks

    pub fn order_tasks(&self, order_id: &str) -> Result<Vec<TaskDef>> {
        let inner = self.inner.lock();
        query_rows(
            &inner.conn,
            "SELECT task_id, def FROM order_tasks WHERE order_id = ? ORDER BY seq",
            params![order_id],
            |r| Ok(task_def(&r.get::<_, String>(0)?, &r.get::<_, Option<String>>(1)?.unwrap_or_default())),
        )
    }

    pub fn add_order_task(&self, order_id: &str, task: &TaskDef) -> Result<()> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            let max = query_one(&inner.conn, "SELECT MAX(seq) FROM order_tasks WHERE order_id = ?", params![order_id], |r| {
                Ok(r.get::<_, Option<i64>>(0)?)
            })?;
            let seq = max.flatten().map_or(0, |m| m + 1);
            inner.conn.prepare_cached(
                "INSERT INTO order_tasks (order_id, task_id, seq, def, dynamic) VALUES (?, ?, ?, ?, ?)",
            )?
            .execute(params![order_id, task.id, seq, dumps_store(&task.to_value()), task.dynamic as i64])?;
            Ok(())
        })
    }

    /// Change the order's own copy of a task. NotFound when the order has no such task.
    pub fn update_order_task(&self, order_id: &str, task: &TaskDef) -> Result<()> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            let changed = inner.conn.prepare_cached("UPDATE order_tasks SET def = ? WHERE order_id = ? AND task_id = ?")?
                .execute(params![dumps_store(&task.to_value()), order_id, task.id])?;
            if changed == 0 {
                return Err(Error::not_found(&task.id));
            }
            Ok(())
        })
    }

    // task states

    /// NotFound when the order has no such task.
    pub fn get_state(&self, order_id: &str, task_id: &str) -> Result<TaskState> {
        let inner = self.inner.lock();
        let text = query_one(
            &inner.conn,
            "SELECT state FROM task_states WHERE order_id = ? AND task_id = ?",
            params![order_id, task_id],
            |r| Ok(r.get::<_, Option<String>>(0)?),
        )?;
        match text {
            Some(text) => Ok(task_state(text.as_deref(), order_id, task_id)),
            None => Err(Error::not_found(task_id)),
        }
    }

    pub fn list_states(&self, order_id: &str) -> Result<Vec<TaskState>> {
        let inner = self.inner.lock();
        query_rows(
            &inner.conn,
            "SELECT s.task_id, s.state FROM task_states s
             LEFT JOIN order_tasks t ON t.order_id = s.order_id AND t.task_id = s.task_id
             WHERE s.order_id = ? ORDER BY COALESCE(t.seq, 1000000000), s.task_id",
            params![order_id],
            |r| {
                let task_id: String = r.get(0)?;
                Ok(task_state(r.get::<_, Option<String>>(1)?.as_deref(), order_id, &task_id))
            },
        )
    }

    /// Stamps `updated_at` with the time of the save. The caller's own copy keeps the time it had.
    /// A float that is not finite is written as 0.0: SQLite and JSON cannot hold it.
    pub fn save_state(&self, state: &TaskState) -> Result<()> {
        let mut stored = state.clone();
        stored.updated_at = now();
        stored.progress = stored.progress.map(finite);
        stored.lease_expires = stored.lease_expires.map(finite);
        stored.spent_usd = finite(stored.spent_usd);
        stored.spent_total_usd = finite(stored.spent_total_usd);
        stored.cap_usd = finite(stored.cap_usd);
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            inner.conn.prepare_cached("INSERT OR REPLACE INTO task_states (order_id, task_id, state) VALUES (?, ?, ?)")?
                .execute(params![stored.order_id, stored.task_id, dumps_store(&stored.to_value())])?;
            Ok(())
        })
    }

    // entries (the pages)

    /// Writes a new version unless the value, rung and unit all equal the latest version's (DESIGN §3.1).
    ///
    /// The same value re-proven at a higher rung is a new version carrying the new rung. inputs, attempt and
    /// hidden do not decide whether a version is new. Hidden versions count here: versions never reuse a number.
    /// The same value confirmed on newer inputs keeps its version, and its provenance becomes those inputs.
    pub fn put_entry(&self, order_id: &str, page: &str, key: &str, value: &Value, put: Put) -> Result<(Entry, bool)> {
        let new_json = dumps_store(value);
        let stood_on = dumps_store(&Value::Array(put.inputs.to_vec()));
        let inner = self.inner.lock();
        self.transaction(|| -> Result<(Entry, bool)> {
            let conn = &inner.conn;
            let latest = latest_row(conn, order_id, page, key)?;
            let version = latest.as_ref().map_or(1, |row| row.version + 1);
            if let Some(mut row) = latest {
                let same = row.value == new_json && row.rung.as_deref() == put.rung && row.unit.as_deref() == put.unit;
                if same {
                    if !put.inputs.is_empty() && row.inputs.as_deref() != Some(stood_on.as_str()) {
                        conn.prepare_cached("UPDATE entries SET inputs = ? WHERE id = ?")?
                            .execute(params![stood_on, row.id])?;
                        row.inputs = Some(stood_on.clone());
                    }
                    return Ok((row.into_entry(), false));
                }
            }
            let created = now();
            conn.prepare_cached(
                "INSERT INTO entries (order_id, page, key, version, value, author, rung, unit, attempt_id,
                 inputs, hidden, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                order_id, page, key, version, new_json, put.author, put.rung, put.unit, put.attempt_id,
                stood_on, put.hidden as i64, created
            ])?;
            let entry = Entry {
                order_id: order_id.into(),
                page: page.into(),
                key: key.into(),
                version,
                value: value.clone(),
                author: put.author.into(),
                rung: put.rung.map(String::from),
                unit: put.unit.map(String::from),
                attempt_id: put.attempt_id,
                inputs: put.inputs.to_vec(),
                hidden: put.hidden,
                created_at: created,
                id: Some(conn.last_insert_rowid()),
            };
            Ok((entry, true))
        })
    }

    /// The newest version. None if there is none, or if it is hidden.
    pub fn latest(&self, order_id: &str, page: &str, key: &str) -> Result<Option<Entry>> {
        self.latest_visible(order_id, page, key, false)
    }

    /// As `latest`, hidden entries too.
    pub fn latest_with_hidden(&self, order_id: &str, page: &str, key: &str) -> Result<Option<Entry>> {
        self.latest_visible(order_id, page, key, true)
    }

    fn latest_visible(&self, order_id: &str, page: &str, key: &str, include_hidden: bool) -> Result<Option<Entry>> {
        let inner = self.inner.lock();
        match latest_row(&inner.conn, order_id, page, key)? {
            Some(row) if include_hidden || !row.hidden => Ok(Some(row.into_entry())),
            _ => Ok(None),
        }
    }

    /// Every version, oldest first. Hidden versions are left out unless include_hidden is True.
    pub fn history(&self, order_id: &str, page: &str, key: &str, include_hidden: bool) -> Result<Vec<Entry>> {
        let mut sql = "SELECT * FROM entries WHERE order_id = ? AND page = ? AND key = ?".to_string();
        if !include_hidden {
            sql.push_str(" AND hidden = 0");
        }
        sql.push_str(" ORDER BY version");
        let inner = self.inner.lock();
        let rows = query_rows(&inner.conn, &sql, params![order_id, page, key], stored_entry)?;
        Ok(rows.into_iter().map(StoredEntry::into_entry).collect())
    }

    /// The newest version of each key (unless all_versions), then the filters of `find`.
    pub fn entries(&self, order_id: &str, page: &str, find: Find) -> Result<Vec<Entry>> {
        let mut sql = "SELECT e.* FROM entries e WHERE e.order_id = ? AND e.page = ?".to_string();
        let mut args = vec![text(order_id), text(page)];
        if !find.all_versions {
            sql.push_str(
                " AND e.version = (SELECT MAX(x.version) FROM entries x \
                 WHERE x.order_id = e.order_id AND x.page = e.page AND x.key = e.key)",
            );
        }
        if let Some(prefix) = find.prefix {
            sql.push_str(" AND e.key LIKE ? ESCAPE '\\'");
            args.push(text(&format!("{}%", like_escape(prefix))));
        }
        if let Some(author) = find.author {
            sql.push_str(" AND e.author = ?");
            args.push(text(author));
        }
        if !find.include_hidden {
            sql.push_str(" AND e.hidden = 0");
        }
        sql.push_str(" ORDER BY e.key, e.version");
        let inner = self.inner.lock();
        let rows = query_rows(&inner.conn, &sql, params_from_iter(args.iter()), stored_entry)?;
        Ok(rows.into_iter().map(StoredEntry::into_entry).collect())
    }

    /// The canary of every hidden test of the order, older versions too. Read inside SQLite: the tests are long.
    pub fn canaries(&self, order_id: &str) -> Result<Vec<String>> {
        let inner = self.inner.lock();
        let found = query_rows(
            &inner.conn,
            "SELECT DISTINCT json_extract(value, '$.canary') AS canary FROM entries
             WHERE order_id = ? AND page = 'tests' AND hidden = 1 AND json_type(value, '$.canary') = 'text'",
            params![order_id],
            |r| Ok(r.get::<_, Option<String>>(0)?),
        )?;
        Ok(found.into_iter().flatten().filter(|c| !c.is_empty()).collect())
    }

    // attempts

    pub fn start_attempt(&self, attempt: &Attempt) -> Result<i64> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<i64> {
            inner.conn.prepare_cached(
                "INSERT INTO attempts (order_id, task_id, try_n, approach, role, workdir, started_at, ended_at,
                 outcome, cost_usd, summary) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                attempt.order_id, attempt.task_id, attempt.try_n, attempt.approach, attempt.role, attempt.workdir,
                finite(attempt.started_at), attempt.ended_at.map(finite), attempt.outcome, finite(attempt.cost_usd),
                attempt.summary
            ])?;
            Ok(inner.conn.last_insert_rowid())
        })
    }

    pub fn finish_attempt(&self, attempt_id: i64, outcome: &str, cost_usd: f64, summary: &str) -> Result<()> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            let changed = inner.conn.prepare_cached(
                "UPDATE attempts SET outcome = ?, cost_usd = ?, summary = ?, ended_at = ? WHERE id = ?",
            )?
            .execute(params![outcome, finite(cost_usd), summary, now(), attempt_id])?;
            if changed == 0 {
                return Err(Error::not_found(attempt_id.to_string()));
            }
            Ok(())
        })
    }

    pub fn attempts(&self, order_id: &str, task_id: Option<&str>) -> Result<Vec<Attempt>> {
        let mut sql = "SELECT * FROM attempts WHERE order_id = ?".to_string();
        let mut args = vec![text(order_id)];
        if let Some(task_id) = task_id {
            sql.push_str(" AND task_id = ?");
            args.push(text(task_id));
        }
        sql.push_str(" ORDER BY started_at, id");
        let inner = self.inner.lock();
        query_rows(&inner.conn, &sql, params_from_iter(args.iter()), attempt_row)
    }

    pub fn get_attempt(&self, attempt_id: i64) -> Result<Option<Attempt>> {
        let inner = self.inner.lock();
        query_one(&inner.conn, "SELECT * FROM attempts WHERE id = ?", params![attempt_id], attempt_row)
    }

    // events

    pub fn add_event(&self, event: &Event) -> Result<i64> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<i64> {
            inner.conn.prepare_cached(
                "INSERT INTO events (order_id, ts, kind, task_id, loop, message, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                event.order_id, finite(event.ts), event.kind, event.task_id, event.loop_id, event.message,
                dumps_store(&event.data)
            ])?;
            Ok(inner.conn.last_insert_rowid())
        })
    }

    /// Events after after_id, oldest first. When there are more than limit: the first ones, or the newest ones.
    pub fn events(&self, order_id: &str, after_id: i64, limit: i64, newest: bool) -> Result<Vec<Event>> {
        let sql = format!(
            "SELECT * FROM events WHERE order_id = ? AND id > ? ORDER BY id {} LIMIT ?",
            if newest { "DESC" } else { "ASC" }
        );
        let inner = self.inner.lock();
        let mut found = query_rows(&inner.conn, &sql, params![order_id, after_id, limit], event_row)?;
        if newest {
            found.reverse();
        }
        Ok(found)
    }

    pub fn last_event_id(&self, order_id: &str) -> Result<i64> {
        let inner = self.inner.lock();
        let last = query_one(&inner.conn, "SELECT MAX(id) FROM events WHERE order_id = ?", params![order_id], |r| {
            Ok(r.get::<_, Option<i64>>(0)?)
        })?;
        Ok(last.flatten().unwrap_or(0))
    }

    // council

    pub fn add_council(&self, order_id: &str, task_id: &str, record: &Value) -> Result<i64> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<i64> {
            inner.conn.prepare_cached("INSERT INTO council (order_id, task_id, created_at, record) VALUES (?, ?, ?, ?)")?
                .execute(params![order_id, task_id, now(), dumps_store(record)])?;
            Ok(inner.conn.last_insert_rowid())
        })
    }

    pub fn council(&self, order_id: &str, task_id: Option<&str>) -> Result<Vec<Value>> {
        let mut sql = "SELECT * FROM council WHERE order_id = ?".to_string();
        let mut args = vec![text(order_id)];
        if let Some(task_id) = task_id {
            sql.push_str(" AND task_id = ?");
            args.push(text(task_id));
        }
        sql.push_str(" ORDER BY created_at, id");
        let inner = self.inner.lock();
        query_rows(&inner.conn, &sql, params_from_iter(args.iter()), council_record)
    }

    // settings

    pub fn get_settings(&self) -> Result<Option<Value>> {
        let inner = self.inner.lock();
        let data = query_one(&inner.conn, "SELECT data FROM settings WHERE id = 1", [], |r| Ok(r.get::<_, String>(0)?))?;
        Ok(data.map(|text| loads(&text).unwrap_or_else(|_| json!({}))))
    }

    pub fn put_settings(&self, settings: &Value) -> Result<()> {
        let inner = self.inner.lock();
        self.transaction(|| -> Result<()> {
            inner.conn.prepare_cached("INSERT OR REPLACE INTO settings (id, data) VALUES (1, ?)")?
                .execute(params![dumps_store(settings)])?;
            Ok(())
        })
    }
}

// ───────────────────────── transactions ─────────────────────────

/// One open transaction (or savepoint). Dropping it without `commit` rolls it back, also while a panic unwinds, and
/// always counts the depth down, so the next call starts from the right place.
struct Frame<'a> {
    inner: &'a Inner,
    outer: bool,
    savepoint: String,
    done: bool,
}

impl<'a> Frame<'a> {
    fn open(inner: &'a Inner) -> Result<Frame<'a>> {
        let depth = inner.depth.get();
        let outer = depth == 0;
        let savepoint = format!("sp_{depth}");
        if outer {
            inner.conn.execute_batch("BEGIN IMMEDIATE")?;
        } else {
            inner.conn.execute_batch(&format!("SAVEPOINT {savepoint}"))?;
        }
        inner.depth.set(depth + 1);
        Ok(Frame { inner, outer, savepoint, done: false })
    }

    fn commit(mut self) -> Result<()> {
        if self.outer {
            self.inner.conn.execute_batch("COMMIT")?;
        } else {
            self.inner.conn.execute_batch(&format!("RELEASE {}", self.savepoint))?;
        }
        self.done = true;
        Ok(())
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        if !self.done {
            let sql = if self.outer {
                "ROLLBACK".to_string()
            } else {
                format!("ROLLBACK TO {0}; RELEASE {0}", self.savepoint)
            };
            // A failed rollback leaves the transaction open, and the next BEGIN reports it.
            let _ = self.inner.conn.execute_batch(&sql);
        }
        self.inner.depth.set(self.inner.depth.get().saturating_sub(1));
    }
}

// ───────────────────────── reading ─────────────────────────

/// A row of the entries table with its value and inputs still as text: the text is what the "same value" check compares.
struct StoredEntry {
    id: i64,
    order_id: String,
    page: String,
    key: String,
    version: i64,
    value: String,
    author: String,
    rung: Option<String>,
    unit: Option<String>,
    attempt_id: Option<i64>,
    inputs: Option<String>,
    hidden: bool,
    created_at: f64,
}

impl StoredEntry {
    /// A value that cannot be read is kept as its raw text, so one bad value never hides the page.
    fn into_entry(self) -> Entry {
        Entry {
            value: loads(&self.value).unwrap_or_else(|_| Value::String(self.value.clone())),
            inputs: inputs_of(self.inputs.as_deref()),
            order_id: self.order_id,
            page: self.page,
            key: self.key,
            version: self.version,
            author: self.author,
            rung: self.rung,
            unit: self.unit,
            attempt_id: self.attempt_id,
            hidden: self.hidden,
            created_at: self.created_at,
            id: Some(self.id),
        }
    }
}

fn stored_entry(r: &Row<'_>) -> Result<StoredEntry> {
    Ok(StoredEntry {
        id: r.get("id")?,
        order_id: r.get("order_id")?,
        page: r.get("page")?,
        key: r.get("key")?,
        version: r.get("version")?,
        value: r.get("value")?,
        author: r.get("author")?,
        rung: r.get("rung")?,
        unit: r.get("unit")?,
        attempt_id: r.get("attempt_id")?,
        inputs: r.get("inputs")?,
        hidden: r.get::<_, i64>("hidden")? != 0,
        created_at: r.get("created_at")?,
    })
}

fn latest_row(conn: &Connection, order_id: &str, page: &str, key: &str) -> Result<Option<StoredEntry>> {
    query_one(
        conn,
        "SELECT * FROM entries WHERE order_id = ? AND page = ? AND key = ? ORDER BY version DESC LIMIT 1",
        params![order_id, page, key],
        stored_entry,
    )
}

/// The inputs of an entry. Anything that is not a list reads as no inputs.
fn inputs_of(text: Option<&str>) -> Vec<Value> {
    match text.and_then(|t| loads(t).ok()) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn order_row(r: &Row<'_>) -> Result<OrderRow> {
    let status: String = r.get("status")?;
    let form: Option<String> = r.get("form")?;
    let settings: Option<String> = r.get("settings")?;
    Ok(OrderRow {
        id: r.get("id")?,
        name: r.get::<_, Option<String>>("name")?.unwrap_or_default(),
        // a status no version knows: Paused, so nothing runs by itself
        status: OrderStatus::parse(&status).unwrap_or(OrderStatus::Paused),
        form: optional_json(form.as_deref()),
        settings: optional_json(settings.as_deref()),
        created_at: r.get("created_at")?,
        finished_at: r.get("finished_at")?,
        note: r.get("note")?,
    })
}

fn attempt_row(r: &Row<'_>) -> Result<Attempt> {
    Ok(Attempt {
        order_id: r.get("order_id")?,
        task_id: r.get("task_id")?,
        try_n: r.get("try_n")?,
        approach: r.get("approach")?,
        role: r.get("role")?,
        workdir: r.get("workdir")?,
        started_at: real_or_zero(r, "started_at")?,
        ended_at: r.get("ended_at")?,
        outcome: r.get("outcome")?,
        cost_usd: real_or_zero(r, "cost_usd")?,
        summary: r.get("summary")?,
        id: Some(r.get("id")?),
    })
}

fn event_row(r: &Row<'_>) -> Result<Event> {
    let data: Option<String> = r.get("data")?;
    Ok(Event {
        order_id: r.get("order_id")?,
        kind: r.get("kind")?,
        message: r.get("message")?,
        task_id: r.get("task_id")?,
        loop_id: r.get("loop")?,
        data: data.as_deref().and_then(|t| loads(t).ok()).unwrap_or_else(|| json!({})),
        ts: real_or_zero(r, "ts")?,
        id: Some(r.get("id")?),
    })
}

/// A council record as Python returned it: the stored fields plus id, task_id and created_at.
fn council_record(r: &Row<'_>) -> Result<Value> {
    let id: i64 = r.get("id")?;
    let task_id: String = r.get("task_id")?;
    let created_at: f64 = r.get("created_at")?;
    let text: Option<String> = r.get("record")?;
    let mut record = match text.as_deref().and_then(|t| loads(t).ok()) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    record.insert("id".into(), json!(id));
    record.insert("task_id".into(), json!(task_id));
    record.insert("created_at".into(), json!(created_at));
    Ok(Value::Object(record))
}

/// A task of the order. One that cannot be read keeps its id and has the other fields empty.
fn task_def(task_id: &str, text: &str) -> TaskDef {
    loads(text)
        .ok()
        .and_then(|v| TaskDef::from_value(&v).ok())
        .unwrap_or_else(|| TaskDef { id: task_id.into(), ..Default::default() })
}

/// A task state as stored. A null counts as left out, so a null (once NaN) gives the default. One that cannot be read
/// is the empty state of its task.
fn task_state(text: Option<&str>, order_id: &str, task_id: &str) -> TaskState {
    text.and_then(|t| state_from_text(t).ok()).unwrap_or_else(|| TaskState::new(order_id, task_id))
}

fn state_from_text(text: &str) -> Result<TaskState> {
    let Value::Object(mut map) = loads(text)? else {
        return Err(Error::other("a task state must be an object"));
    };
    map.retain(|_, v| !v.is_null());
    Ok(serde_json::from_value(Value::Object(map))?)
}

/// The JSON of a stored field. NULL reads as null; text that cannot be read reads as an empty object.
fn optional_json(text: Option<&str>) -> Value {
    match text {
        Some(text) => loads(text).unwrap_or_else(|_| json!({})),
        None => Value::Null,
    }
}

/// A float that SQLite or JSON cannot hold is written as 0.0.
fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

/// A REAL column that may be NULL (SQLite stores NaN as NULL): NULL reads as 0.0.
fn real_or_zero(r: &Row<'_>, name: &str) -> Result<f64> {
    Ok(r.get::<_, Option<f64>>(name)?.unwrap_or(0.0))
}

/// Every row of a query, read by `map`.
fn query_rows<T, P: Params>(conn: &Connection, sql: &str, args: P, mut map: impl FnMut(&Row<'_>) -> Result<T>) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(args)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(map(row)?);
    }
    Ok(out)
}

/// The first row of a query, or None.
fn query_one<T, P: Params>(conn: &Connection, sql: &str, args: P, map: impl FnOnce(&Row<'_>) -> Result<T>) -> Result<Option<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(args)?;
    let found = match rows.next()? {
        Some(row) => Some(map(row)?),
        None => None,
    };
    Ok(found)
}

// ───────────────────────── small helpers ─────────────────────────

fn text(s: &str) -> Sql {
    Sql::Text(s.to_string())
}

/// `_like_escape`: the prefix is matched as plain text, so % and _ are not wildcards.
fn like_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
