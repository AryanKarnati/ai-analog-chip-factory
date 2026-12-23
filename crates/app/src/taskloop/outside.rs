//! OUTSIDE: the signed files go to the foundry (DESIGN §5.3, §5.5 P, T).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Flow, Job, TaskLoop};

impl TaskLoop {
    /// Bundles the signed files, checks them against the signed checksums, submits them to the foundry, and records the answer.
    pub(crate) fn outside(&self, job: &Job) -> Flow<()> { todo!() }
}
