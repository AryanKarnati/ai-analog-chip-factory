//! SQLite storage for the factory (DESIGN.md §3.2). One connection, guarded by one lock that a thread may take again.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::contracts::{Attempt, Entry, Event, OrderRow, OrderStatus, TaskDef, TaskState};
use crate::{Error, Result};
use parking_lot::{ReentrantMutex, ReentrantMutexGuard};
use rusqlite::Connection;
use serde_json::Value;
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

impl Store {
    /// Opens (or makes) the database file, with its folder. WAL, NORMAL sync, a small page cache.
    pub fn open(path: &Path) -> Result<Store> { todo!() }
    pub fn memory() -> Result<Store> { todo!() }
    /// Take the lock for longer than one call. The same thread may take it again.
    pub fn lock(&self) -> Guard<'_> { Guard(self.inner.lock()) }

    /// Outermost call: BEGIN IMMEDIATE ... COMMIT (ROLLBACK on error or panic). A nested call is a SAVEPOINT, so a
    /// failing inner block undoes only its own writes. Holds the lock throughout.
    pub fn transaction<T, E: From<Error>>(&self, work: impl FnOnce() -> std::result::Result<T, E>) -> std::result::Result<T, E> { todo!() }

    // orders
    pub fn create_order(&self, order_id: &str, name: &str, form: &Value, settings: &Value, tasks: &[TaskDef]) -> Result<()> { todo!() }
    pub fn get_order(&self, order_id: &str) -> Result<Option<OrderRow>> { todo!() }
    pub fn list_orders(&self) -> Result<Vec<OrderRow>> { todo!() }
    pub fn update_order(&self, order_id: &str, change: OrderUpdate) -> Result<()> { todo!() }
    pub fn next_order_number(&self) -> Result<i64> { todo!() }
    pub fn order_tasks(&self, order_id: &str) -> Result<Vec<TaskDef>> { todo!() }
    pub fn add_order_task(&self, order_id: &str, task: &TaskDef) -> Result<()> { todo!() }
    /// Change the order's own copy of a task. NotFound when the order has no such task.
    pub fn update_order_task(&self, order_id: &str, task: &TaskDef) -> Result<()> { todo!() }

    // task states
    /// NotFound when the order has no such task.
    pub fn get_state(&self, order_id: &str, task_id: &str) -> Result<TaskState> { todo!() }
    pub fn list_states(&self, order_id: &str) -> Result<Vec<TaskState>> { todo!() }
    pub fn save_state(&self, state: &TaskState) -> Result<()> { todo!() }

    // entries (the pages)
    /// Writes a new version unless the value, rung and unit all equal the latest version's. True: a new version.
    pub fn put_entry(&self, order_id: &str, page: &str, key: &str, value: &Value, put: Put) -> Result<(Entry, bool)> { todo!() }
    pub fn latest(&self, order_id: &str, page: &str, key: &str) -> Result<Option<Entry>> { todo!() }
    /// As `latest`, hidden entries too.
    pub fn latest_with_hidden(&self, order_id: &str, page: &str, key: &str) -> Result<Option<Entry>> { todo!() }
    pub fn history(&self, order_id: &str, page: &str, key: &str, include_hidden: bool) -> Result<Vec<Entry>> { todo!() }
    pub fn entries(&self, order_id: &str, page: &str, find: Find) -> Result<Vec<Entry>> { todo!() }
    pub fn canaries(&self, order_id: &str) -> Result<Vec<String>> { todo!() }

    // attempts
    pub fn start_attempt(&self, attempt: &Attempt) -> Result<i64> { todo!() }
    pub fn finish_attempt(&self, attempt_id: i64, outcome: &str, cost_usd: f64, summary: &str) -> Result<()> { todo!() }
    pub fn attempts(&self, order_id: &str, task_id: Option<&str>) -> Result<Vec<Attempt>> { todo!() }
    pub fn get_attempt(&self, attempt_id: i64) -> Result<Option<Attempt>> { todo!() }

    // events
    pub fn add_event(&self, event: &Event) -> Result<i64> { todo!() }
    pub fn events(&self, order_id: &str, after_id: i64, limit: i64, newest: bool) -> Result<Vec<Event>> { todo!() }
    pub fn last_event_id(&self, order_id: &str) -> Result<i64> { todo!() }

    // council
    pub fn add_council(&self, order_id: &str, task_id: &str, record: &Value) -> Result<i64> { todo!() }
    pub fn council(&self, order_id: &str, task_id: Option<&str>) -> Result<Vec<Value>> { todo!() }

    // settings
    pub fn get_settings(&self) -> Result<Option<Value>> { todo!() }
    pub fn put_settings(&self, settings: &Value) -> Result<()> { todo!() }
}
