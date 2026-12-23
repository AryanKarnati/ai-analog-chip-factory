//! The fence: what an agent may not read (§5.4), and the scans of what it left behind for what it read anyway (P5, P8).
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use super::{Approach, Flow, Inputs, Job, TaskLoop};
use indexmap::IndexSet;
use std::path::Path;

impl TaskLoop {
    pub(crate) fn maker_deny(&self, job: &Job, inp: &Inputs, approach: usize) -> Flow<Vec<String>> { todo!() }
    pub(crate) fn checker_deny(&self, job: &Job, workdir: &Path) -> Flow<Vec<String>> { todo!() }
    pub(crate) fn redteam_deny(&self, job: &Job) -> Flow<Vec<String>> { todo!() }
    /// Every hidden item of other tasks' sealed lists, as the byte forms it can take in a file (§5.5 H).
    pub(crate) fn sealed_forms(&self, job: &Job, folder: &Path) -> Flow<Vec<IndexSet<Vec<u8>>>> { todo!() }
    /// What of the hidden tests is in the folder (or its transcript), as the breach's text. None when nothing is.
    pub(crate) fn breached(&self, job: &Job, folder: &Path) -> Flow<Option<&'static str>> { todo!() }
    /// Journals a breach and voids the approach.
    pub(crate) fn breach(&self, job: &Job, ap: &mut Approach, text: &str) -> Flow<()> { todo!() }
    /// True if a transcript in the folder names the factory's database, its controls or its checker folder (P8).
    pub(crate) fn p8_hit(&self, job: &Job, folder: &Path) -> Flow<bool> { todo!() }
}

/// A checker's transcript holds its hidden test, so it is replaced: the raw log is deleted and transcript.txt keeps one line
/// per tool call (name only) and the summary, with every secret removed.
pub(crate) fn scrub_transcript(workdir: &Path, summary: &[String], secrets: &[&str]) -> Flow<()> { todo!() }
