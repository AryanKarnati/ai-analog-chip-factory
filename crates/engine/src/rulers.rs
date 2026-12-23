//! Rulers and tools that change, and the computer they run on.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use serde_json::Value;
use std::path::Path;

impl Engine {
    pub fn register_ruler(&self, order_id: &str, task_id: &str, name: &str, source: &Path, description: &str) -> Result<bool> { todo!() }
    pub fn change_ruler(&self, order_id: &str, task_id: &str, name: &str, source: &Path, description: &str, record: &Value) -> Result<bool> { todo!() }
    /// A tool got a new version: every posted task whose redo says so runs again. tools None: any tool. Returns the tasks.
    pub(crate) fn stale_on_tool_change(&self, order_id: &str, tools: Option<&[String]>, exclude: Option<&str>) -> Result<Vec<String>> { todo!() }
    /// Keeps what this computer runs. The first time it only stores it; a change reruns the tasks that care.
    pub fn check_machine(&self, order_id: &str, versions: &Value) -> Result<Vec<String>> { todo!() }
}
