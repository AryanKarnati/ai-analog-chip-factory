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

pub mod crash;
pub mod groups;
pub mod place;
pub mod queue;
pub mod watch;

use factory_core::util::{Signal, note};
use serde_json::{json, Value};
use std::fs::File;
use std::io;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use queue::{JobRec, Shared, StopFlag};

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
    pub fn work_out(computer: u64, memory_limit_gb: f64, agent_memory_gb: f64) -> Limits {
        let total = if memory_limit_gb > 0.0 {
            gb_bytes(memory_limit_gb).min(computer.saturating_sub(GB))
        } else {
            computer.saturating_sub((computer / 5).max(GB + GB / 2))
        };
        // Never under 512 MB for all jobs (but never more than the computer has), never under 256 MB for one job.
        let total = total.max(MIN_TOTAL).min(computer);
        let per_job = if agent_memory_gb > 0.0 {
            gb_bytes(agent_memory_gb).min(total)
        } else {
            (total / 2).clamp(GB, 8 * GB).min(total)
        };
        Limits { total, per_job: per_job.max(MIN_PER_JOB).min(total) }
    }
}

const MIN_TOTAL: u64 = 512 * MB;
const MIN_PER_JOB: u64 = 256 * MB;

fn gb_bytes(gb: f64) -> u64 {
    (gb * GB as f64) as u64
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
    shared: Arc<Shared>,
}

/// A running job. Dropping it stops everything it still runs and gives its memory back.
pub struct Job {
    rec: Arc<JobRec>,
    shared: Arc<Shared>,
}

impl Guard {
    /// No limits and no queue: for the dry run, whose programs are the factory's own.
    pub fn off() -> Arc<Guard> {
        let limits = Limits { total: 0, per_job: 0 };
        Arc::new(Guard { shared: Shared::new(limits, None, queue::system_memory_probe(), true) })
    }

    pub fn new(limits: Limits, place: Place) -> Arc<Guard> {
        let groups = match place {
            Place::Groups(jobs) => match groups::set_total(&jobs, limits.total) {
                Ok(()) => Some(jobs),
                Err(err) => {
                    note(format!("The guard could not limit the jobs ({err}), so it watches them itself."));
                    None
                }
            },
            Place::Watch => None,
        };
        let shared = Shared::new(limits, groups, queue::system_memory_probe(), false);
        watch::spawn(&shared);
        Arc::new(Guard { shared })
    }

    /// Waits until there is memory for the job, then starts its account. None when `cancel` was set while it waited.
    /// `on_wait` gets one plain sentence, once, when the job has to wait.
    pub fn start(
        self: &Arc<Self>,
        kind: Kind,
        label: &str,
        cancel: Option<&Signal>,
        on_wait: Option<&dyn Fn(&str)>,
    ) -> Option<Job> {
        if self.shared.book.lock().closed {
            return None;
        }
        if self.shared.off {
            let rec = Arc::new(JobRec::new(0, label, kind, 0, 0, None));
            return Some(Job { rec, shared: self.shared.clone() });
        }
        let rec = self.shared.acquire(kind, label, cancel, on_wait)?;
        Some(Job { rec, shared: self.shared.clone() })
    }

    pub fn limits(&self) -> Limits {
        self.shared.book.lock().limits
    }

    /// For the jobs that start from now on, and at once for all jobs together.
    pub fn set_limits(&self, limits: Limits) {
        let mut book = self.shared.book.lock();
        book.limits = limits;
        if let Some(jobs) = &self.shared.groups {
            let _ = groups::set_total(jobs, limits.total);
        }
        self.shared.changed.notify_all();
    }

    /// Stops every program of every running job at once (a second Ctrl+C). No job is let in after it, and a program
    /// that a job entered before the stop cannot start (its spawn fails).
    pub fn stop_all(&self) {
        self.shared.close();
        if self.shared.off {
            return;
        }
        let running: Vec<Arc<JobRec>> = self.shared.book.lock().running.clone();
        for rec in &running {
            self.shared.stop_job(rec);
        }
        for rec in &running {
            if let Some(dir) = &rec.group {
                groups::wait_empty(dir, Duration::from_secs(2));
            }
        }
        // One sweep more, for a program that got past its check just before the flag was set.
        for rec in &running {
            self.shared.stop_job(rec);
        }
    }

    /// The tag of this guard's programs (for tests and for what an earlier factory left behind).
    #[doc(hidden)]
    pub fn mark(&self) -> String {
        self.shared.mark.clone()
    }

    /// How many jobs wait for memory.
    pub fn waiting(&self) -> usize {
        self.shared.book.lock().waiting.len()
    }

    /// What the dashboard shows (see DESIGN-RUST.md, "The guard", for the exact keys).
    pub fn status(&self) -> Value {
        let shared = &self.shared;
        let mode = if shared.off {
            "off"
        } else if shared.groups.is_some() {
            "limits"
        } else {
            "watching"
        };
        let mem = (shared.probe)();
        let (limits, running, waiting, stopped_done, last) = {
            let book = shared.book.lock();
            let waiting: Vec<String> = book.waiting.iter().map(|w| w.label.clone()).collect();
            (book.limits, book.running.clone(), waiting, book.stopped_done, book.last_stopped.clone())
        };
        let rows: Vec<(Arc<JobRec>, u64, u64)> = running.into_iter().map(|r| {
            let used = r.used();
            let peak = r.peak();
            (r, used, peak)
        }).collect();
        let used_total: u64 = rows.iter().map(|(_, used, _)| *used).sum();
        let stopped = stopped_done + rows.iter().map(|(r, _, _)| r.kills()).sum::<u64>();
        let shown: Vec<Value> = rows
            .iter()
            .map(|(r, used, peak)| {
                json!({
                    "label": r.label,
                    "kind": r.kind_name(),
                    "used_gb": gb(*used),
                    "peak_gb": gb(*peak),
                    "since": r.since,
                })
            })
            .collect();
        json!({
            "mode": mode,
            "total_gb": gb(limits.total),
            "per_agent_gb": gb(limits.per_job),
            "used_gb": gb(used_total),
            "computer_gb": gb(mem.map_or(0, |m| m.total)),
            "free_gb": gb(mem.map_or(0, |m| m.available)),
            "running": shown,
            "waiting": waiting,
            "stopped": stopped,
            "last_stopped": last.map(|(label, at)| json!({"label": label, "at": at})),
        })
    }
}

/// Bytes as GB with one decimal.
fn gb(bytes: u64) -> f64 {
    ((bytes as f64 / GB as f64) * 10.0).round() / 10.0
}

impl Job {
    /// Makes the command start inside this job. Call it on every command the job starts, right before spawn().
    ///
    /// The command is put in the job's control group (or, without one, its pid is learned for the watch), its oom score
    /// rises, and it is tagged with the job's number. Once the guard has stopped, the spawn fails: the child joins first
    /// and then checks the stop flag, so a stop either finds the child in the group or the child sees the flag. Its
    /// environment loses FACTORY_OWN_PLACE, the runtime directory and the session bus, so that an accidental
    /// `systemd-run --user` fails. Open: a program that wants to can still write to
    /// the control groups as the same user. The sandbox (a read-only /sys) and the task loop's scan of the processes cover
    /// that; Landlock is not possible, since bubblewrap must be able to mount.
    pub fn enter(&self, command: &mut Command) {
        // Only the command's environment changes: this process keeps its own.
        command.env_remove(place::MARK);
        if self.shared.off {
            return;
        }
        command.env_remove("XDG_RUNTIME_DIR").env_remove("DBUS_SESSION_BUS_ADDRESS");
        command.env(watch::TAG, format!("{}-{}", self.shared.mark, self.rec.id));
        let join = match &self.rec.group {
            Some(dir) => groups::join_file(dir).map(Join::Cgroup).map_err(errno),
            None => watch::child_pipe(&self.rec).map(Join::Pipe).map_err(errno),
        };
        let stop = self.shared.stop.clone();
        // SAFETY: the closure runs between fork and exec in the child. It calls only write, open, close, getpid and
        // atomic loads, which are async-signal-safe, and it allocates nothing and takes no lock.
        unsafe {
            command.pre_exec(move || join_child(&join, &stop));
        }
    }

    /// How many programs of this job were stopped for using too much memory.
    pub fn memory_kills(&self) -> u64 {
        if self.shared.off {
            return 0;
        }
        self.note_kernel_stop();
        self.rec.kills()
    }

    /// Notes a stop the kernel made since the last look (the dashboard's last stop).
    fn note_kernel_stop(&self) {
        if self.rec.sync_oom() {
            self.shared.note_stop(&self.rec.label);
        }
    }

    /// The most memory the job used at once, in bytes (0: not measured).
    pub fn peak(&self) -> u64 {
        if self.shared.off {
            return 0;
        }
        self.rec.peak()
    }

    /// The most memory it may use, in bytes (0: no limit).
    pub fn limit(&self) -> u64 {
        self.rec.limit
    }

    /// Stops every program of the job at once.
    pub fn stop(&self) {
        if self.shared.off {
            return;
        }
        self.shared.stop_job(&self.rec);
    }

    /// The job's control group, while it lives (for tests).
    #[doc(hidden)]
    pub fn group_dir(&self) -> Option<PathBuf> {
        self.rec.group.clone()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.shared.off {
            return;
        }
        self.stop();
        if let Some(dir) = &self.rec.group {
            groups::wait_empty(dir, Duration::from_secs(2));
        }
        self.note_kernel_stop();
        self.shared.release(&self.rec);
    }
}

/// What the child does with its pid or its place, written in pre_exec.
enum Join {
    /// the child joins this control group
    Cgroup(File),
    /// the child writes its pid to this pipe
    Pipe(File),
}

fn errno(err: io::Error) -> i32 {
    err.raw_os_error().unwrap_or(libc::EIO)
}

/// Runs in the child between fork and exec. An error here makes the spawn fail: a program that cannot join its group
/// never runs outside it, and a program that comes after a stop never runs at all.
fn join_child(join: &Result<Join, i32>, stop: &StopFlag) -> io::Result<()> {
    match join {
        Err(errno) => return Err(io::Error::from_raw_os_error(*errno)),
        Ok(Join::Cgroup(file)) => {
            // SAFETY: write is async-signal-safe; the file is open until the command is gone.
            if unsafe { libc::write(file.as_raw_fd(), b"0".as_ptr().cast(), 1) } != 1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Join::Pipe(file)) => {
            // SAFETY: getpid cannot fail; write is async-signal-safe and the buffer lives on the stack.
            let pid = unsafe { libc::getpid() }.to_le_bytes();
            if unsafe { libc::write(file.as_raw_fd(), pid.as_ptr().cast(), pid.len()) } != pid.len() as isize {
                return Err(io::Error::last_os_error());
            }
        }
    }
    if stop.is_set() {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    set_oom_adj();
    Ok(())
}

/// Raises the child's oom_score_adj to 500, so that the kernel stops its programs before the website. Failure is
/// ignored: the job still runs, only with the default score.
fn set_oom_adj() {
    // SAFETY: open, write and close are async-signal-safe; the path and the text are constants.
    unsafe {
        let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY);
        if fd < 0 {
            return;
        }
        let _ = libc::write(fd, b"500".as_ptr().cast(), 3);
        libc::close(fd);
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) fn guard_with_probe(limits: Limits, probe: queue::Probe) -> Arc<Guard> {
    Arc::new(Guard { shared: Shared::new(limits, None, probe, false) })
}

/// A guard whose jobs get control groups in `jobs` (a plain folder in the tests).
#[cfg(test)]
pub(crate) fn guard_with_groups(limits: Limits, jobs: PathBuf, probe: queue::Probe) -> Arc<Guard> {
    Arc::new(Guard { shared: Shared::new(limits, Some(jobs), probe, false) })
}

/// A computer with plenty of free memory.
#[cfg(test)]
pub(crate) fn calm_probe() -> queue::Probe {
    Arc::new(|| Some(queue::Meminfo { total: 8 * GB, available: 6 * GB }))
}
