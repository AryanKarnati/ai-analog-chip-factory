//! Failed tries, spend, and what a council decision changes (DESIGN §4.7, 5.5 B and V).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use factory_core::contracts::TaskState;
use indexmap::IndexMap;
use serde_json::Value;

impl Engine {
    pub fn add_spend(&self, order_id: &str, task_id: &str, usd: f64, counts_to_cap: bool) -> Result<()> { todo!() }
    pub fn foundry_attempts(&self, order_id: &str) -> Result<usize> { todo!() }
    /// A try failed. Returns "retry" or what Python's fail_try returns. kind: "case", "finding" or "void".
    pub fn fail_try(&self, order_id: &str, task_id: &str, loop_id: &str, case: &str, attempt_id: Option<i64>, kind: &str) -> Result<String> { todo!() }
    /// Puts a posted task back to work with the reason (a JSON object with "by"). False when there is nothing to reopen.
    pub(crate) fn reopen_one(&self, order_id: &str, st: &mut TaskState, why: &Value) -> Result<bool> { todo!() }
    pub fn sit_again(&self, order_id: &str, task_id: &str) -> Result<()> { todo!() }
    pub fn apply_council(&self, order_id: &str, task_id: &str, decision: &Value) -> Result<()> { todo!() }
    pub fn apply_decision(&self, order_id: &str, task_id: &str, record: &Value) -> Result<()> { todo!() }
    pub fn decisions(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> { todo!() }
    /// task id -> its tripwire texts, newest last
    pub fn tripwires(&self, order_id: &str, task_ids: &[String]) -> Result<IndexMap<String, Vec<String>>> { todo!() }
    pub fn runner_up(&self, order_id: &str, task_id: &str) -> Result<Option<Value>> { todo!() }
}
