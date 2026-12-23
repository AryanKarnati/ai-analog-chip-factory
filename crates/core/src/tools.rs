//! ToolRegistry: the Tools page, ruler locks and the tools' files (DESIGN.md §7). `health` lives in Machine.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::Result;
use crate::blueprint::Blueprint;
use crate::contracts::TaskDef;
use crate::store::Store;
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Knows every tool the blueprint names, which ones are rulers, and who may change them.
pub struct ToolRegistry {
    names: Vec<String>,
    makers: IndexSet<String>,
    tool_builders: Value,
    builtin: PathBuf,
    runs: PathBuf,
}

/// What `materialize` made: `index` is the tools.json record, `expected` maps each ready ruler to its sha256.
#[derive(Debug, Clone, Default)]
pub struct Materialized {
    pub index: Value,
    pub expected: IndexMap<String, String>,
}

impl ToolRegistry {
    /// builtin_dir None: assets/tools of this repository.
    pub fn new(blueprint: &Blueprint, builtin_dir: Option<&Path>, runs_dir: &Path) -> ToolRegistry { todo!() }
    pub fn names(&self) -> &[String] { todo!() }
    pub fn is_ruler(&self, name: &str) -> bool { todo!() }
    pub fn builders(&self, name: &str) -> Vec<String> { todo!() }
    pub fn description(&self, name: &str) -> String { todo!() }
    pub fn builtin_path(&self, name: &str) -> Option<PathBuf> { todo!() }
    /// The starting entries for the tools page, one per tool.
    pub fn seed_entries(&self) -> Result<Vec<Value>> { todo!() }
    pub fn materialize(&self, order_id: &str, store: &Store, dest: &Path, names: &[String]) -> Result<Materialized> { todo!() }
    pub fn verify_rulers(&self, dest: &Path, expected: &IndexMap<String, String>) -> Vec<String> { todo!() }
    pub fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool { todo!() }
}
