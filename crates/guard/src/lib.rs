//! Keeps the computer alive while agents work.
//!
//! On 2026-12-22 one agent's Python program took 7 GB. Linux stopped it, and systemd then closed every program started
//! from the same terminal: the website, the other agents and the terminal itself. Three layers keep that from
//! happening again:
//!
//! 1. A place of its own (`place`). The factory moves into its own control group, outside the terminal's.
//! 2. A limit on each job (`groups`). An agent or a test, with every program it starts, gets a control group with a
//!    memory limit. A program that goes over it is stopped; the agent, the other agents and the website carry on.
//! 3. A queue (`queue`). A job starts only when there is memory for it. Until then it waits.
//!
//! Where there are no control groups, `watch` measures each job and stops the largest program itself. It also watches
//! the whole computer, whatever uses the memory. `crash` notices that the factory was stopped without warning.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

pub mod crash;
pub mod groups;
pub mod place;
pub mod queue;
pub mod watch;

use factory_core::util::Signal;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

pub const GB: u64 = 1 << 30;
pub const MB: u64 = 1 << 20;

/// How much memory jobs may use, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// all jobs together
    pub total: u64,
    /// one job, with every program it starts
    pub per_job: u64,
}

impl Limits {
    /// From the settings (GB, 0 = work it out) and the computer's memory in bytes.
    pub fn work_out(computer: u64, memory_limit_gb: f64, agent_memory_gb: f64) -> Limits { todo!() }
}

/// What a job is: it decides how much memory is set aside for it before it may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// a maker, a checker or a red team: it runs programs
    Agent,
    /// a council seat: it only thinks and writes
    Seat,
    /// a task's test, or a ruler's self-test
    Test,
}

/// How jobs are kept inside their limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The control group that holds one group per job (made by `place::settle`).
    Groups(PathBuf),
    /// No control groups here: measure the jobs and stop the largest program.
    Watch,
}

/// The factory's one guard. Every program an agent or a test starts goes through a `Job` of it.
pub struct Guard {
    // SKELETON: only `off()` works so far. The builder of this crate decides what is in here.
    off: bool,
}

/// A running job. Dropping it stops everything it still runs and gives its memory back.
pub struct Job {
    // SKELETON: a job of `Guard::off()`. The builder of this crate decides what is in here.
    off: bool,
}

impl Guard {
    /// No limits and no queue: for the dry run, whose programs are the factory's own.
    pub fn off() -> Arc<Guard> { Arc::new(Guard { off: true }) }
    pub fn new(limits: Limits, place: Place) -> Arc<Guard> { todo!() }

    /// Waits until there is memory for the job, then starts its account. None when `cancel` was set while it waited.
    /// `on_wait` gets one plain sentence, once, when the job has to wait.
    pub fn start(self: &Arc<Self>, kind: Kind, label: &str, cancel: Option<&Signal>, on_wait: Option<&dyn Fn(&str)>) -> Option<Job> { if self.off { Some(Job { off: true }) } else { todo!() } }

    pub fn limits(&self) -> Limits { todo!() }
    /// For the jobs that start from now on, and at once for all jobs together.
    pub fn set_limits(&self, limits: Limits) { todo!() }
    /// How many jobs wait for memory.
    pub fn waiting(&self) -> usize { 0 }
    /// What the dashboard shows (see DESIGN-RUST.md, "The guard", for the exact keys).
    pub fn status(&self) -> Value { todo!() }
}

impl Job {
    /// Makes the command start inside this job. Call it on every command the job starts, right before spawn().
    pub fn enter(&self, command: &mut Command) { if !self.off { todo!() } }
    /// How many programs of this job were stopped for using too much memory.
    pub fn memory_kills(&self) -> u64 { 0 }
    /// The most memory the job used at once, in bytes (0: not measured).
    pub fn peak(&self) -> u64 { 0 }
    /// The most memory it may use, in bytes (0: no limit).
    pub fn limit(&self) -> u64 { 0 }
    /// Stops every program of the job at once.
    pub fn stop(&self) { if !self.off { todo!() } }
}
