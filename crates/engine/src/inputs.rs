//! What a task reads, and what moved since its last post.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use factory_core::contracts::{Attempt, InputsInfo};
use serde_json::Value;

impl Engine {
    /// The versions a task stands on, and the readable entries on its pages (DESIGN §4.4, 5.5 N).
    pub fn inputs_for(&self, order_id: &str, task_id: &str) -> Result<InputsInfo> { todo!() }
    /// [{"page","key","version"}] of everything the task reads.
    pub(crate) fn provenance(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> { todo!() }
    /// What moved since the task's last post, why it was reopened, and what that post made (DESIGN 5.5 D and V).
    pub fn rerun_context(&self, order_id: &str, task_id: &str) -> Result<Option<Value>> { todo!() }
    pub fn last_post(&self, order_id: &str, task_id: &str) -> Result<Option<Attempt>> { todo!() }
    pub fn rung_gaps(&self, order_id: &str) -> Result<Vec<Value>> { todo!() }
    /// The hidden items of every sealed file: [{"task","name","items"}]. Only the engine and checkers read them.
    pub fn sealed_items(&self, order_id: &str) -> Result<Vec<Value>> { todo!() }
}

/// Keys that are stored but never count as a move (DESIGN 5.5 C, D and G).
pub(crate) fn never_moves(key: &str) -> bool { todo!() }
