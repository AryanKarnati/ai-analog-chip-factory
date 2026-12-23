//! The watch (3.4): without control groups it measures each job and stops the largest program of a job over its limit.
//! With or without them, it stops the largest program of the largest job when the computer runs short of memory.
use crate::groups;
use crate::queue::{self, JobRec, Shared};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the watch looks.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// A process, as the watch knows it: its pid and its start time, which tells a pid's owner from a later owner of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Proc {
    pub pid: i32,
    pub start: u64,
}

/// A program of a job with its memory: resident pages minus shared pages, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Program {
    pub pid: i32,
    pub start: u64,
    pub mem: u64,
}

/// What the watch keeps for a job without control groups.
#[derive(Default)]
pub(crate) struct Tracked {
    /// the programs the job started, learned through the pipes
    roots: Vec<Proc>,
    /// the programs of the job at the last look
    seen: Vec<Proc>,
    /// the read ends of the pipes the commands write their pids to
    pipes: Vec<File>,
    /// pids read from the pipes that the next look has not yet seen in the process table
    pending: Vec<i32>,
}

/// The fields of /proc/<pid>/stat that the watch uses.
struct Stat {
    state: char,
    ppid: i32,
    start: u64,
}

/// The processes of the computer at one look.
pub(crate) struct Table {
    stats: HashMap<i32, Stat>,
    children: HashMap<i32, Vec<i32>>,
}

/// The watch's memory: how many looks in a row found the computer short of memory.
#[derive(Default)]
pub(crate) struct Watcher {
    low_looks: u32,
}

/// Starts the watch thread. It ends when the guard and its jobs are gone.
pub(crate) fn spawn(shared: &Arc<Shared>) {
    let weak = Arc::downgrade(shared);
    let started = std::thread::Builder::new().name("guard-watch".into()).spawn(move || {
        let mut watcher = Watcher::default();
        loop {
            let Some(shared) = weak.upgrade() else { break };
            watcher.tick(&shared);
            drop(shared);
            std::thread::sleep(LOOK_EVERY);
        }
    });
    if started.is_err() {
        eprintln!("The guard could not start its watch thread.");
    }
}

/// The pipe a command writes its pid to, for the watch. Returns the end the child writes to; the other end is kept by
/// the job.
pub(crate) fn child_pipe(rec: &JobRec) -> io::Result<File> {
    let mut fds = [0i32; 2];
    // SAFETY: pipe2 writes two file descriptors into the array it is given.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just made and belong to nobody else.
    let (read, write) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    // SAFETY: fcntl with F_GETFL and F_SETFL only changes the flags of our own descriptor.
    unsafe {
        let flags = libc::fcntl(read.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(read.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    rec.watch.lock().pipes.push(read);
    Ok(write)
}

/// Reads the fields of one process. None when it does not exist or has ended.
fn read_stat(pid: i32) -> Option<Stat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat(&text)
}

/// Parses /proc/<pid>/stat. The name in brackets may hold spaces, so the fields are counted after its last ')'.
fn parse_stat(text: &str) -> Option<Stat> {
    let after = text.rsplit_once(')')?.1;
    let fields: Vec<&str> = after.split_whitespace().collect();
    let state = fields.first()?.chars().next()?;
    let ppid = fields.get(1)?.parse().ok()?;
    let start = fields.get(19)?.parse().ok()?;
    Some(Stat { state, ppid, start })
}

/// Every process that is alive, with its children.
fn scan() -> Table {
    let mut stats = HashMap::new();
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
            let Some(stat) = read_stat(pid) else { continue };
            if stat.state == 'Z' || stat.state == 'X' {
                continue;
            }
            children.entry(stat.ppid).or_default().push(pid);
            stats.insert(pid, stat);
        }
    }
    Table { stats, children }
}

impl Table {
    /// True when the process with this pid and start time is alive.
    fn same(&self, p: Proc) -> bool {
        self.stats.get(&p.pid).is_some_and(|s| s.start == p.start)
    }
}

/// Resident pages minus shared pages of a process, in bytes.
fn memory_of(pid: i32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut fields = text.split_whitespace().skip(1).map(|f| f.parse::<u64>().ok());
    let resident = fields.next()??;
    let shared = fields.next()??;
    Some(resident.saturating_sub(shared) * page_size())
}

fn page_size() -> u64 {
    // SAFETY: sysconf only reads a system setting.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 { size as u64 } else { 4096 }
}

/// Reads the pids the job's commands wrote to their pipes. Called before the look at the process table, so that a
/// program that started before the look is in the table.
fn drain_pipes(tracked: &mut Tracked) {
    tracked.pipes.retain_mut(|pipe| loop {
        let mut buf = [0u8; 4];
        match pipe.read(&mut buf) {
            Ok(4) => tracked.pending.push(i32::from_le_bytes(buf)),
            Ok(0) => return false,
            Ok(_) => return true,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return true,
            Err(_) => return false,
        }
    });
}

/// The programs of a job without control groups: its root programs, their descendants, and every program of the
/// job at the last look that still has the same start time (a program whose parent ended keeps belonging).
fn members(job: &JobRec, table: &Table) -> Vec<Proc> {
    let mut tracked = job.watch.lock();
    for pid in std::mem::take(&mut tracked.pending) {
        if let Some(stat) = table.stats.get(&pid) {
            tracked.roots.push(Proc { pid, start: stat.start });
        }
    }
    tracked.roots.retain(|p| table.same(*p));
    let mut set: Vec<Proc> = Vec::new();
    for p in tracked.roots.iter().chain(tracked.seen.iter()) {
        if table.same(*p) && !set.contains(p) {
            set.push(*p);
        }
    }
    let mut next = 0;
    while next < set.len() {
        let parent = set[next].pid;
        for child in table.children.get(&parent).into_iter().flatten() {
            if set.iter().all(|p| p.pid != *child) {
                if let Some(stat) = table.stats.get(child) {
                    set.push(Proc { pid: *child, start: stat.start });
                }
            }
        }
        next += 1;
    }
    tracked.seen = set.clone();
    set
}

/// The programs of a job with control groups: the pids its group holds.
fn group_members(dir: &Path, table: &Table) -> Vec<Proc> {
    groups::procs(dir)
        .into_iter()
        .filter_map(|pid| table.stats.get(&pid).map(|stat| Proc { pid, start: stat.start }))
        .collect()
}

fn with_memory(procs: Vec<Proc>) -> Vec<Program> {
    procs
        .into_iter()
        .filter_map(|p| memory_of(p.pid).map(|mem| Program { pid: p.pid, start: p.start, mem }))
        .collect()
}

/// Sends SIGKILL to a program, when it is still the same one and never the factory, pid 0 or pid 1.
fn kill_if_same(p: Proc) -> bool {
    if p.pid <= 1 || p.pid == std::process::id() as i32 {
        return false;
    }
    let same = read_stat(p.pid).is_some_and(|s| s.start == p.start);
    // SAFETY: kill only sends a signal to a process that the check above found to be the same one.
    same && unsafe { libc::kill(p.pid, libc::SIGKILL) } == 0
}

/// Stops every program of a job without control groups, at once.
pub(crate) fn stop_all(rec: &JobRec) {
    drain_pipes(&mut rec.watch.lock());
    let table = scan();
    let procs = members(rec, &table);
    for p in &procs {
        kill_if_same(*p);
    }
    wait_gone(&procs, Duration::from_secs(2));
}

/// Waits until the programs have ended (a zombie has ended). True when they are gone within `within`.
fn wait_gone(procs: &[Proc], within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        let gone = procs.iter().all(|p| match read_stat(p.pid) {
            Some(stat) => stat.start != p.start || stat.state == 'Z' || stat.state == 'X',
            None => true,
        });
        if gone {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The largest program; the first one of equal size.
fn largest(programs: &[Program]) -> Option<Program> {
    programs.iter().copied().fold(None, |best, p| match best {
        Some(b) if b.mem >= p.mem => Some(b),
        _ => Some(p),
    })
}

/// One job at one look: its programs and their memory.
struct View {
    job: Arc<JobRec>,
    programs: Vec<Program>,
    used: u64,
}

/// The job that uses the most memory; the first one of equal size.
fn largest_job(views: &[View]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, v) in views.iter().enumerate() {
        if best.is_none_or(|b| v.used > views[b].used) {
            best = Some(i);
        }
    }
    best
}

impl Watcher {
    /// One look: the jobs' memory, the limits of each job, the total, and the computer's free memory.
    pub(crate) fn tick(&mut self, shared: &Shared) {
        let running: Vec<Arc<JobRec>> = shared.book.lock().running.clone();
        for job in &running {
            drain_pipes(&mut job.watch.lock());
        }
        let table = if running.is_empty() { None } else { Some(scan()) };
        let mut views = Vec::new();
        if let Some(table) = &table {
            for job in running {
                let programs = match (&job.group, shared.groups.is_some()) {
                    (Some(dir), true) => {
                        note_kernel_stops(shared, &job);
                        with_memory(group_members(dir, table))
                    }
                    (None, false) => {
                        let programs = with_memory(members(&job, table));
                        let used: u64 = programs.iter().map(|p| p.mem).sum();
                        job.used.store(used, std::sync::atomic::Ordering::Relaxed);
                        job.peak.fetch_max(used, std::sync::atomic::Ordering::Relaxed);
                        programs
                    }
                    _ => continue,
                };
                let used: u64 = programs.iter().map(|p| p.mem).sum();
                views.push(View { job, programs, used });
            }
        }
        if shared.groups.is_none() {
            self.enforce_limits(shared, &mut views);
        }
        self.low_memory(shared, &mut views);
    }

    /// Without control groups: stops the largest program of each job over its limit, then the largest program of the
    /// largest job when all the jobs together are over the total.
    fn enforce_limits(&mut self, shared: &Shared, views: &mut [View]) {
        for v in views.iter_mut() {
            if v.job.limit > 0 && v.used > v.job.limit {
                stop_one(shared, v);
            }
        }
        let total = shared.book.lock().limits.total;
        let all: u64 = views.iter().map(|v| v.used).sum();
        if total > 0 && all > total {
            if let Some(i) = largest_job(views) {
                stop_one(shared, &mut views[i]);
            }
        }
    }

    /// When the computer's available memory is below the floor twice in a row, stops the largest program of the
    /// largest job. Only programs of jobs are ever stopped.
    fn low_memory(&mut self, shared: &Shared, views: &mut [View]) {
        let Some(mem) = (shared.probe)() else { return };
        if mem.available >= queue::floor(mem.total) {
            self.low_looks = 0;
            return;
        }
        self.low_looks += 1;
        if self.low_looks < 2 {
            return;
        }
        self.low_looks = 0;
        if let Some(i) = largest_job(views) {
            stop_one(shared, &mut views[i]);
        }
    }
}

/// Stops the largest program of a view's job. Its memory leaves the view's total.
fn stop_one(shared: &Shared, v: &mut View) {
    let Some(p) = largest(&v.programs) else { return };
    if !kill_if_same(Proc { pid: p.pid, start: p.start }) {
        return;
    }
    v.used = v.used.saturating_sub(p.mem);
    v.programs.retain(|q| q.pid != p.pid);
    v.job.stops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    shared.note_stop(&v.job.label);
}

/// With control groups, the kernel does the stopping: this only keeps the count and the line the dashboard shows.
fn note_kernel_stops(shared: &Shared, job: &JobRec) {
    let before = job.kills();
    if job.read_oom() > before {
        shared.note_stop(&job.label);
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
