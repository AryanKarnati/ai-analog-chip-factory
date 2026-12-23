//! Loads the blueprint (parallel/src/data.json) and computes its work graph exactly as parallel/src/graph.js does.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::Result;
use crate::contracts::TaskDef;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

/// The blueprint as data: tasks, stages, pages, tools and simulation settings.
#[derive(Debug, Clone)]
pub struct Blueprint {
    pub raw: Value,
    /// tasks by id, in file order
    pub tasks: IndexMap<String, TaskDef>,
    pub stage_order: Vec<String>,
    pub stages: IndexMap<String, Value>,
    pub maker_tools: IndexSet<String>,
}

impl Blueprint {
    pub fn new(raw: Value) -> Result<Blueprint> { todo!() }
    /// Reads the blueprint JSON (default: util::blueprint_json()).
    pub fn load(path: Option<&Path>) -> Result<Blueprint> { todo!() }
    /// raw["sim"]
    pub fn sim(&self) -> &Value { &self.raw["sim"] }
    pub fn tool_names(&self) -> Vec<String> { todo!() }
    pub fn is_ruler(&self, name: &str) -> bool { todo!() }
    pub fn tool_builders(&self, name: &str) -> Vec<String> { todo!() }
    pub fn req_ids(&self) -> Vec<String> { todo!() }
    /// A list of plain error lines; empty when the blueprint is consistent.
    pub fn validate(&self) -> Vec<String> { todo!() }
}

/// The static work graph: who feeds whom, how many steps deep, and the ready-list rank (DESIGN.md 4.2).
#[derive(Debug)]
pub struct Graph {
    pub tasks: IndexMap<String, TaskDef>,
    pub feeds: IndexMap<String, Vec<String>>,
    pub used_by: IndexMap<String, Vec<String>>,
    uses: IndexMap<String, Vec<String>>,
    pub step: IndexMap<String, i64>,
    pub remaining: IndexMap<String, i64>,
    pub max_step: i64,
    pub rank: Vec<String>,
    pub critical: HashSet<String>,
    before: Mutex<IndexMap<String, Arc<Vec<String>>>>,
}

impl Graph {
    pub fn new(tasks: &[TaskDef], stage_order: &[String], extra_uses: &IndexMap<String, Vec<String>>) -> Result<Graph> { todo!() }
    /// Static uses plus any extra uses for this task.
    pub fn uses_of(&self, task_id: &str) -> &[String] { todo!() }
    /// Everything upstream of a task, through needs and uses, in rank order (computed once per task, then kept).
    pub fn before(&self, task_id: &str) -> Arc<Vec<String>> { todo!() }
    /// Tasks that feed this one or use it, no duplicates, feeds first.
    pub fn dependents(&self, task_id: &str) -> Vec<String> { todo!() }
}
