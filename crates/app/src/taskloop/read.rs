//! READ: what a try reads, written to its inputs/ and tools/ folders (DESIGN §5.1).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Flow, Inputs, Job, TaskLoop};
use factory_core::contracts::{Entry, InputsInfo, TaskDef};
use serde_json::Value;

impl TaskLoop {
    /// Writes the try's inputs/ and tools/ folders. The folder name is unique to this claim (§5.4).
    pub(crate) fn read(&self, job: &Job, n: i64, hint: Option<&str>) -> Flow<Inputs> { todo!() }
    /// Every case that broke an earlier try, in try order.
    pub(crate) fn cases(&self, job: &Job) -> Flow<Vec<String>> { todo!() }
}

/// Numeric inputs at a lower rung than this task's, at most LOWER_MAX (§5.5 G).
pub(crate) fn lower_entries(task: &TaskDef, info: &InputsInfo) -> Vec<Value> { todo!() }
/// The stored test is used as it is only if it was written for the same versions, cases, decisions and reasons to reopen.
pub(crate) fn reusable(open: &Entry, inp: &Inputs) -> bool { todo!() }
