//! The queue (3.3): who may start, the books of the running jobs, and the computer's free memory.
use crate::{groups, watch, Kind, Limits, MB};
use factory_core::util::{now, Signal};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the computer's memory is now, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meminfo {
    pub total: u64,
    pub available: u64,
}

/// Reads the computer's memory. Replaceable, so that tests can pretend; None when it cannot be read.
pub type Probe = Arc<dyn Fn() -> Option<Meminfo> + Send + Sync>;

/// The memory that is set aside for a job that runs programs or thinks: at least this much.
const SHARE_FLOOR: u64 = 512 * MB;
/// A waiting job looks at the free memory at least this often.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// A waiting job looks for a cancel this often.
const POLL: Duration = Duration::from_millis(50);

/// The computer's memory, read from /proc/meminfo.
pub fn system_memory_probe() -> Probe {
    Arc::new(system_memory)
}

fn system_memory() -> Option<Meminfo> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |key: &str| {
        text.lines().find_map(|line| line.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok())
    };
    Some(Meminfo { total: kb("MemTotal:")? * 1024, available: kb("MemAvailable:")? * 1024 })
}

/// The memory that must stay free: the larger of 300 MB and 4 % of the computer's memory (3.4).
pub fn floor(computer: u64) -> u64 {
    (300 * MB).max(computer / 25)
}

/// The memory set aside for a job before it starts: half its limit for a job that runs programs, 512 MB for a seat,
/// never more than the total.
pub fn share_of(kind: Kind, per_job: u64, total: u64) -> u64 {
    let share = match kind {
        Kind::Agent | Kind::Test => (per_job / 2).max(SHARE_FLOOR),
        Kind::Seat => SHARE_FLOOR,
    };
    share.min(total)
}

/// The one plain sentence a job that has to wait says.
pub(crate) fn wait_sentence(label: &str) -> String {
    format!("{label} waits for free memory. It starts by itself.")
}

/// The books of the guard: the limits, what is set aside, the running jobs and the queue.
pub(crate) struct Book {
    pub limits: Limits,
    /// the memory set aside for the running jobs, in bytes
    pub set_aside: u64,
    pub running: Vec<Arc<JobRec>>,
    pub waiting: VecDeque<Waiter>,
    /// the programs stopped for memory by the jobs that already ended
    pub stopped_done: u64,
    pub last_stopped: Option<(String, f64)>,
    next_ticket: u64,
    next_id: u64,
    /// control groups that could not be removed yet
    stale: Vec<PathBuf>,
}

pub(crate) struct Waiter {
    ticket: u64,
    pub label: String,
}

/// The account of one running job.
pub(crate) struct JobRec {
    pub label: String,
    pub kind: Kind,
    pub since: f64,
    /// the memory limit of this job, in bytes (0: none)
    pub limit: u64,
    /// the memory set aside for it, in bytes
    pub share: u64,
    /// its control group, when there are control groups
    pub group: Option<PathBuf>,
    /// the stops the kernel made, as memory.events counts them (control groups)
    pub oom: AtomicU64,
    /// the stops the guard made itself (watch)
    pub stops: AtomicU64,
    /// watch: the memory the job used at the last look
    pub used: AtomicU64,
    /// watch: the most memory the job used at one look
    pub peak: AtomicU64,
    /// watch: which pids belong to the job
    pub watch: Mutex<watch::Tracked>,
}

impl JobRec {
    pub fn new(label: &str, kind: Kind, limit: u64, share: u64, group: Option<PathBuf>) -> JobRec {
        JobRec {
            label: label.to_string(),
            kind,
            since: now(),
            limit,
            share,
            group,
            oom: AtomicU64::new(0),
            stops: AtomicU64::new(0),
            used: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            watch: Mutex::new(watch::Tracked::default()),
        }
    }

    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Agent => "agent",
            Kind::Seat => "seat",
            Kind::Test => "test",
        }
    }

    /// Every program stopped for memory in this job so far.
    pub fn kills(&self) -> u64 {
        self.oom.load(Ordering::Relaxed) + self.stops.load(Ordering::Relaxed)
    }

    /// Reads the kernel's count of stops and returns every stop so far.
    pub fn read_oom(&self) -> u64 {
        if let Some(dir) = &self.group {
            self.oom.fetch_max(groups::oom_kills(dir), Ordering::Relaxed);
        }
        self.kills()
    }

    /// The memory the job uses now, in bytes.
    pub fn used(&self) -> u64 {
        match &self.group {
            Some(dir) => groups::current(dir),
            None => self.used.load(Ordering::Relaxed),
        }
    }

    /// The most memory the job used at once, in bytes.
    pub fn peak(&self) -> u64 {
        match &self.group {
            Some(dir) => groups::peak(dir),
            None => self.peak.load(Ordering::Relaxed),
        }
    }
}

pub(crate) struct Shared {
    pub off: bool,
    /// the jobs' control groups, when there are control groups
    pub groups: Option<PathBuf>,
    pub probe: Probe,
    pub book: Mutex<Book>,
    pub changed: Condvar,
}

impl Shared {
    pub fn new(limits: Limits, groups: Option<PathBuf>, probe: Probe, off: bool) -> Arc<Shared> {
        let book = Book {
            limits,
            set_aside: 0,
            running: Vec::new(),
            waiting: VecDeque::new(),
            stopped_done: 0,
            last_stopped: None,
            next_ticket: 0,
            next_id: 1,
            stale: Vec::new(),
        };
        Arc::new(Shared { off, groups, probe, book: Mutex::new(book), changed: Condvar::new() })
    }

    /// True when a job with this share may start now: nothing runs, or it fits in the total and the computer has
    /// half its share free on top of the floor (3.3, 3.4).
    fn fits(&self, book: &Book, share: u64) -> bool {
        if book.running.is_empty() {
            return true;
        }
        if book.set_aside + share > book.limits.total {
            return false;
        }
        match (self.probe)() {
            Some(m) => m.available >= floor(m.total) + share / 2,
            None => true,
        }
    }

    /// Waits for the job's turn and admits it. None when `cancel` was set while it waited.
    pub fn acquire(
        &self,
        kind: Kind,
        label: &str,
        cancel: Option<&Signal>,
        on_wait: Option<&dyn Fn(&str)>,
    ) -> Option<Arc<JobRec>> {
        let mut book = self.book.lock();
        let ticket = book.next_ticket;
        book.next_ticket += 1;
        let share = share_of(kind, book.limits.per_job, book.limits.total);
        if !book.waiting.is_empty() || !self.fits(&book, share) {
            book.waiting.push_back(Waiter { ticket, label: label.to_string() });
            MutexGuard::unlocked(&mut book, || {
                if let Some(say) = on_wait {
                    say(&wait_sentence(label));
                }
            });
            if !self.wait_turn(&mut book, ticket, share, cancel) {
                return None;
            }
        }
        let id = book.next_id;
        book.next_id += 1;
        book.stale.retain(|dir| !groups::remove(dir));
        let per_job = book.limits.per_job;
        let group = self.groups.as_ref().and_then(|jobs| groups::make_job(jobs, id, per_job).ok());
        let rec = Arc::new(JobRec::new(label, kind, per_job, share, group));
        book.set_aside += share;
        book.running.push(rec.clone());
        Some(rec)
    }

    /// Waits until this ticket is first in the queue and fits. False when cancelled.
    fn wait_turn(&self, book: &mut MutexGuard<'_, Book>, ticket: u64, share: u64, cancel: Option<&Signal>) -> bool {
        let mut looked: Option<Instant> = None;
        loop {
            if cancel.is_some_and(|c| c.is_set()) {
                book.waiting.retain(|w| w.ticket != ticket);
                self.changed.notify_all();
                return false;
            }
            if looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY) {
                looked = Some(Instant::now());
                let at_front = book.waiting.front().is_some_and(|w| w.ticket == ticket);
                if at_front && self.fits(book, share) {
                    book.waiting.pop_front();
                    self.changed.notify_all();
                    return true;
                }
            }
            let woke = self.changed.wait_for(book, POLL);
            if !woke.timed_out() {
                looked = None;
            }
        }
    }

    /// Gives a finished job's memory back and wakes the waiting jobs. Its control group must be empty already.
    pub fn release(&self, rec: &Arc<JobRec>) {
        let mut book = self.book.lock();
        book.running.retain(|r| !Arc::ptr_eq(r, rec));
        book.set_aside = book.set_aside.saturating_sub(rec.share);
        book.stopped_done += rec.kills();
        if let Some(dir) = &rec.group {
            book.stale.push(dir.clone());
        }
        book.stale.retain(|dir| !groups::remove(dir));
        self.changed.notify_all();
    }

    /// Records a program stopped for memory: the count, and the line the dashboard shows.
    pub fn note_stop(&self, label: &str) {
        self.book.lock().last_stopped = Some((label.to_string(), now()));
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
