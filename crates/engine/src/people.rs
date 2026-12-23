//! What only a person or the foundry can do (DESIGN §4.9, §4.10).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use indexmap::IndexMap;
use serde_json::Value;

impl Engine {
    /// What a signature of this task covers: each need's version, summary, numbers and files (DESIGN 5.5 P).
    pub fn covers(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> { todo!() }
    /// seen, seen_decisions: task -> the version (the number of council decisions) the person was shown.
    pub fn sign(&self, order_id: &str, task_id: &str, signer: &str, note: &str, seen: Option<&IndexMap<String, i64>>,
                seen_decisions: Option<&IndexMap<String, i64>>) -> Result<()> { todo!() }
    pub fn foundry_wait(&self, order_id: &str, task_id: &str, loop_id: &str) -> Result<()> { todo!() }
    pub fn foundry_result(&self, order_id: &str, task_id: &str, accepted: bool, report: &str, checksums: Option<&str>,
                          none_shown: bool) -> Result<()> { todo!() }
}
