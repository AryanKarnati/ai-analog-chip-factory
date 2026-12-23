//! What the website draws (DESIGN §4.11).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use serde_json::Value;

impl Engine {
    pub fn snapshot(&self, order_id: &str, after_event: i64) -> Result<Value> { todo!() }
    /// The blueprint JSON with the order's own task list, each task carrying state, tries, progress, lease.
    pub fn order_spec(&self, order_id: &str) -> Result<Value> { todo!() }
}
