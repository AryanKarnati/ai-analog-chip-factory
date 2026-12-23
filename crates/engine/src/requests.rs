//! Requests become lab tasks, and the journal (DESIGN §4.8, §3.1).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use factory_core::contracts::{Entry, TaskDef};

/// What a journal entry holds besides its text.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Journal<'a> {
    /// "finding", "case", "council", "tripwire" ...
    pub kind: &'a str,
    pub rerun: Option<&'a str>,
    pub tripwire: Option<&'a str>,
}

impl Engine {
    /// Turns a request into a dynamic lab task, or into a link when made_by names a task that makes it. Returns its key.
    pub fn open_request(&self, order_id: &str, from_task: &str, kind: &str, title: &str, detail: &str, made_by: Option<&str>) -> Result<String> { todo!() }
    pub fn optional(&self, order_id: &str, task_id: &str) -> Result<bool> { todo!() }
    /// The council lets a requested lab task go. Called inside the caller's transaction.
    pub(crate) fn end_lab(&self, order_id: &str, d: &TaskDef, argument: &str) -> Result<()> { todo!() }
    pub fn asked_for(&self, order_id: &str, task_id: &str) -> Result<Vec<String>> { todo!() }
    /// One journal entry per text: the same text merges and counts up. Called inside the caller's transaction.
    pub(crate) fn write_journal(&self, order_id: &str, task_id: &str, text: &str, how: Journal) -> Result<Entry> { todo!() }
    pub fn journal(&self, order_id: &str, task_id: &str, text: &str, kind: &str) -> Result<Entry> { todo!() }
}
