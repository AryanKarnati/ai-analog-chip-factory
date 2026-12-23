//! The queue (3.3): who may start, the books of the running jobs, and the computer's free memory.
use crate::{groups, watch, Kind, Limits, MB};
use factory_core::util::{note, now, token_hex, Signal};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static MARK: OnceLock<String> = OnceLock::new();
static JOB_NUMBER: AtomicU64 = AtomicU64::new(1);

/// The tag of this process's programs: one per process, so that the runs folder's note can name it before a guard exists.
/// Job numbers are unique in the process, so the tags of two guards in one process never meet.
pub fn process_mark() -> &'static str {
    MARK.get_or_init(|| token_hex(8))
}

fn next_job_number() -> u64 {
    JOB_NUMBER.fetch_add(1, Ordering::Relaxed)
}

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
/// A wait shorter than this is not mentioned: when limits are small, jobs wait for a moment all the time.
const SAY_AFTER: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(3) };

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
    /// control groups that could not be removed yet
    stale: Vec<PathBuf>,
    /// set when the factory ends: no job is let in any more
    pub closed: bool,
}

pub(crate) struct Waiter {
    ticket: u64,
    pub label: String,
}

/// Takes a job out of the line when its waiting ends early: a cancel, or a panic of a listener (declared before the book's
/// guard, so that the book is unlocked before this one locks it again).
struct Queued<'a> {
    shared: &'a Shared,
    ticket: u64,
    armed: bool,
}

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.shared.book.lock().waiting.retain(|w| w.ticket != self.ticket);
            self.shared.changed.notify_all();
        }
    }
}

/// The account of one running job.
pub(crate) struct JobRec {
    /// the job number: the tag of its programs is FACTORY_JOB=<mark>-<id>
    pub id: u64,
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
    pub fn new(id: u64, label: &str, kind: Kind, limit: u64, share: u64, group: Option<PathBuf>) -> JobRec {
        JobRec {
            id,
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

    /// Reads the kernel's count of stops. True when it rose since the last read: the caller then notes the stop.
    pub fn sync_oom(&self) -> bool {
        let Some(dir) = &self.group else { return false };
        let now = groups::oom_kills(dir);
        self.oom.fetch_max(now, Ordering::Relaxed) < now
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

/// Set when the guard stops. A child forked before the stop checks it after it has joined its group or pipe (see
/// `Job::enter`), so the flag lives in a shared mapping made before any child exists: the child sees what the parent sets
/// later.
pub(crate) struct StopFlag {
    /// the flag in the shared mapping (0 when the mapping could not be made)
    shared: usize,
    local: AtomicBool,
}

impl StopFlag {
    pub fn new() -> StopFlag {
        // SAFETY: a new anonymous page, shared with the children made from now on; the address is checked below.
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        let shared = if page == libc::MAP_FAILED {
            note("The guard could not share its stop flag with the programs, so a program started during a stop may run.");
            0
        } else {
            page as usize
        };
        StopFlag { shared, local: AtomicBool::new(false) }
    }

    pub fn set(&self) {
        self.local.store(true, Ordering::SeqCst);
        if let Some(flag) = self.shared_flag() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn is_set(&self) -> bool {
        self.local.load(Ordering::SeqCst) || self.shared_flag().is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    fn shared_flag(&self) -> Option<&AtomicBool> {
        // SAFETY: the page lives as long as this flag (see Drop) and its zeroed bytes are a valid AtomicBool(false).
        (self.shared != 0).then(|| unsafe { &*(self.shared as *const AtomicBool) })
    }
}

const PAGE: usize = 4096;

impl Drop for StopFlag {
    fn drop(&mut self) {
        if self.shared != 0 {
            // SAFETY: the page was made by mmap in `new` and is unmapped only here.
            unsafe { libc::munmap(self.shared as *mut libc::c_void, PAGE) };
        }
    }
}

pub(crate) struct Shared {
    pub off: bool,
    /// set by `close`; read by the children of `Job::enter`
    pub stop: Arc<StopFlag>,
    /// tells this guard's programs from others: the tag of its jobs starts with it
    pub mark: String,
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
            stale: Vec::new(),
            closed: false,
        };
        let mark = process_mark().to_string();
        let stop = Arc::new(StopFlag::new());
        Arc::new(Shared { off, mark, stop, groups, probe, book: Mutex::new(book), changed: Condvar::new() })
    }

    /// The memory set aside for a job of this kind, from the limits as they are now.
    fn share_now(book: &Book, kind: Kind) -> u64 {
        share_of(kind, book.limits.per_job, book.limits.total)
    }

    /// Ends the admission: no job is let in any more, and the waiting ones stop waiting (the factory is ending).
    pub fn close(&self) {
        self.stop.set();
        self.book.lock().closed = true;
        self.changed.notify_all();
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
        if cancel.is_some_and(|c| c.is_set()) {
            return None;
        }
        let ticket = {
            let mut book = self.book.lock();
            if book.closed {
                return None;
            }
            book.next_ticket += 1;
            book.next_ticket - 1
        };
        let mut queued = Queued { shared: self, ticket, armed: false };
        let mut book = self.book.lock();
        if book.closed {
            return None;
        }
        if !book.waiting.is_empty() || !self.fits(&book, Self::share_now(&book, kind)) {
            book.waiting.push_back(Waiter { ticket, label: label.to_string() });
            queued.armed = true;
            let say = || {
                if let Some(say) = on_wait {
                    say(&wait_sentence(label));
                }
            };
            if !self.wait_turn(&mut book, ticket, kind, cancel, &say) {
                queued.armed = false;
                return None;
            }
        }
        queued.armed = false;
        // The share is taken from the limits as they are at admission, not as they were when the job came in line.
        let share = Self::share_now(&book, kind);
        let id = next_job_number();
        book.stale.retain(|dir| !groups::remove(dir));
        let per_job = book.limits.per_job;
        let group = match &self.groups {
            Some(jobs) => match groups::make_job(jobs, id, per_job) {
                Ok(dir) => Some(dir),
                Err(err) => {
                    note(format!("The guard could not make a group for {label} ({err}), so it watches this job itself."));
                    None
                }
            },
            None => None,
        };
        let rec = Arc::new(JobRec::new(id, label, kind, per_job, share, group));
        book.set_aside += share;
        book.running.push(rec.clone());
        Some(rec)
    }

    /// Stops every program of a running job at once.
    pub fn stop_job(&self, rec: &JobRec) {
        match &rec.group {
            Some(dir) => groups::kill_all(dir),
            None => watch::stop_all(rec, &self.mark),
        }
    }

    /// Waits until this ticket is first in the queue and fits. False when cancelled. `say` is called once, without the lock, when
    /// the wait has lasted SAY_AFTER.
    fn wait_turn(
        &self,
        book: &mut MutexGuard<'_, Book>,
        ticket: u64,
        kind: Kind,
        cancel: Option<&Signal>,
        say: &dyn Fn(),
    ) -> bool {
        let began = Instant::now();
        let mut said = false;
        let mut looked: Option<Instant> = None;
        loop {
            if book.closed || cancel.is_some_and(|c| c.is_set()) {
                book.waiting.retain(|w| w.ticket != ticket);
                self.changed.notify_all();
                return false;
            }
            if looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY) {
                looked = Some(Instant::now());
                let at_front = book.waiting.front().is_some_and(|w| w.ticket == ticket);
                if at_front && self.fits(book, Self::share_now(book, kind)) {
                    book.waiting.pop_front();
                    self.changed.notify_all();
                    return true;
                }
            }
            if !said && began.elapsed() >= SAY_AFTER {
                said = true;
                MutexGuard::unlocked(book, say);
                looked = None;                       // much can have happened meanwhile
                continue;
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
