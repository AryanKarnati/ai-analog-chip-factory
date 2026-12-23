//! Posting: a maker's answer goes to the pages, and everything that stands on it moves (DESIGN §4.5, §4.6).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use indexmap::IndexMap;
use serde_json::Value;
use std::path::Path;

/// The end of a post, a signature or the foundry's acceptance.
pub(crate) struct Landing<'a> {
    pub used: &'a IndexMap<String, i64>,
    pub changed: bool,
    /// the kind and the text of the log line
    pub kind: &'a str,
    pub message: &'a str,
    pub loop_id: Option<&'a str>,
    pub data: Value,
    pub attempt_id: Option<i64>,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn post(&self, order_id: &str, task_id: &str, loop_id: &str, attempt_id: Option<i64>, answer: &Value,
                used_versions: &IndexMap<String, i64>, approach_dir: Option<&Path>, held: bool) -> Result<()> { todo!() }
    /// Shared bookkeeping for post, sign and foundry accept: version, inputs, DONE, propagate, refresh.
    pub(crate) fn land(&self, order_id: &str, task_id: &str, landing: Landing) -> Result<()> { todo!() }
}
