//! Leases: who works on what. Claim, heartbeat, release, hold, give up, and what is left after a restart.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use factory_core::contracts::{Step, TaskState};
use serde_json::Value;

/// Clears a task's lease and puts it back on the ready list (refresh decides the final status).
pub(crate) fn free(st: &mut TaskState) { todo!() }

impl Engine {
    /// At start-up: gives back every lease a loop held. Returns how many.
    pub fn recover(&self) -> Result<usize> { todo!() }
    pub fn claim(&self, order_id: &str, loop_id: &str) -> Result<Option<String>> { todo!() }
    pub fn hold(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str, retry_at: Option<f64>) -> Result<()> { todo!() }
    /// {"until": unix time, "reason"} while the order is held, else None.
    pub fn holding(&self, order_id: &str) -> Option<Value> { todo!() }
    pub fn clear_hold(&self, order_id: &str) -> Result<()> { todo!() }
    /// Extends the lease. False when the loop no longer holds the task (it must stop quietly).
    pub fn heartbeat(&self, order_id: &str, task_id: &str, loop_id: &str, step: Step, progress: Option<f64>) -> Result<bool> { todo!() }
    pub fn restart_requested(&self, order_id: &str, task_id: &str) -> Result<bool> { todo!() }
    pub fn begin_rerun(&self, order_id: &str, task_id: &str) -> Result<()> { todo!() }
    pub fn release(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str) -> Result<()> { todo!() }
    pub fn give_up(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str) -> Result<()> { todo!() }
}
