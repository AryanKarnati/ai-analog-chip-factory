//! The work graph engine (DESIGN.md §4): statuses, leases, posts, staleness, signatures, requests, the finish line.
//!
//! Every public method holds the store's lock, which is the engine's own lock too: the two can never wait for each other.
//! Writes that belong together run inside `store.transaction()`. Statuses are only decided by `derive` (through
//! `refresh`); nothing else sets READY, BLOCKED, DONE or PERSON.
//!
//! The parts, one file each: `core` (reads, the status rule, refresh), `orders`, `leases`, `inputs`, `rulers`, `post`,
//! `council`, `requests`, `people` (signatures and the foundry) and `view` (what the website draws).

mod core;
mod council;
mod inputs;
mod leases;
mod orders;
mod people;
mod post;
mod requests;
mod rulers;
mod sha1;
mod stash;
mod view;

#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests1;
#[cfg(test)]
mod tests2;
#[cfg(test)]
mod tests3;

pub use crate::core::{byte_forms, contains, holds_sealed, sealed_texts};
pub use crate::orders::StageMoney;

use factory_core::Result;
use factory_core::blueprint::{Blueprint, Graph};
use factory_core::contracts::{Settings, TaskDef};
use factory_core::store::Store;
use factory_core::tools::ToolRegistry;
use factory_core::util;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the engine asks the tool registry. Tests hand in a small one.
pub trait Tools: Send + Sync {
    fn seed_entries(&self) -> Result<Vec<Value>>;
    fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool;
}

impl Tools for ToolRegistry {
    fn seed_entries(&self) -> Result<Vec<Value>> {
        ToolRegistry::seed_entries(self)
    }
    fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool {
        ToolRegistry::may_change(self, task, tool_name)
    }
}

/// Holds the order graph state: who may run, what is stale, what is waiting for a person.
pub struct Engine {
    pub store: Arc<Store>,
    pub blueprint: Arc<Blueprint>,
    pub runs_dir: PathBuf,
    tools: Arc<dyn Tools>,
    settings: Mutex<Settings>,
    /// Kept in memory only. Locked for a moment at a time, never while anything else is called.
    kept: Mutex<Kept>,
    /// A secret whole number below n (`util::secret_below`). Tests put a known one here.
    draw: Box<dyn Fn(u64) -> u64 + Send + Sync>,
}

#[derive(Default)]
struct Kept {
    /// per order its graph, until a task is added or extra uses change
    graphs: HashMap<String, Arc<Graph>>,
    /// orders whose states changed since the last full refresh
    dirty: HashSet<String>,
    /// per order the earliest lease expiry the last full refresh saw (None: no loop holds a lease). An order that is
    /// missing here gets a full one.
    next_expiry: HashMap<String, Option<f64>>,
    /// orders that wait for an agent service (DESIGN 5.5 E)
    holds: HashMap<String, Hold>,
    /// `Stamp::others` at the last refresh
    others: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
struct Hold {
    until: f64,
    reason: String,
    /// how long the last hold with no known retry time waited; doubled by the next one
    step: Option<f64>,
}

impl Engine {
    /// settings None: the ones the store holds, else the defaults.
    pub fn new(store: Arc<Store>, blueprint: Arc<Blueprint>, runs_dir: &Path, settings: Option<Settings>, tools: Arc<dyn Tools>)
        -> Result<Engine> {
        let settings = match settings {
            Some(s) => s,
            None => store.get_settings()?.map_or_else(Settings::default, |v| Settings::from_value(&v)),
        };
        Ok(Engine { store, blueprint, runs_dir: runs_dir.to_path_buf(), tools, settings: Mutex::new(settings),
                    kept: Mutex::new(Kept::default()), draw: Box::new(util::secret_below) })
    }

    /// The factory's settings: what orders placed from now on start with.
    pub fn settings(&self) -> Settings {
        self.settings.lock().clone()
    }
}

#[cfg(test)]
mod tests4;
#[cfg(test)]
mod tests5;
