//! The watch (3.4): measures the jobs that have no control group and stops programs that go over a limit. With or without
//! control groups, it stops the largest program of the largest job when the computer runs short of memory.
use crate::groups;
use crate::queue::{self, JobRec, Shared};
use factory_core::util::note;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the watch looks.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// How many rounds of stopping a job's programs may find new programs (each round stops them at once).
const STOP_ROUNDS: usize = 10;
/// A stop ends when this many looks in a row find no new program, this far apart.
const QUIET_LOOKS: usize = 3;
const QUIET_GAP: Duration = Duration::from_millis(2);
/// After the kill, the looks go on this many times at most, each new program is killed.
const SWEEPS: usize = 5;
/// A stop takes at most this long before the kill.
const STOP_TIME: Duration = Duration::from_millis(200);
/// The variable that tags every program of a job: FACTORY_JOB=<mark>-<job number>.
pub(crate) const TAG: &str = "FACTORY_JOB";

/// A process, as the watch knows it: its pid and its start time, which tells a pid's owner from a later owner of it. Its
/// process group is kept too: a stop kills the groups of the programs it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Proc {
    pub pid: i32,
    pub start: u64,
    pub pgid: i32,
}

/// A program of a job with its memory, in bytes.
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
    pub seen: Vec<Proc>,
    /// the read ends of the pipes the commands write their pids to
    pipes: Vec<File>,
    /// pids read from the pipes that the next look has not yet seen in the process table
    pending: Vec<i32>,
}

/// The fields of /proc/<pid>/stat that the watch uses.
struct Stat {
    state: char,
    ppid: i32,
    pgid: i32,
    start: u64,
}

/// The processes of the computer at one look.
pub(crate) struct Table {
    stats: HashMap<i32, Stat>,
    children: HashMap<i32, Vec<i32>>,
    /// the job number of each process that carries this guard's tag
    jobs: HashMap<i32, u64>,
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
        let mut noted = false;
        loop {
            let Some(shared) = weak.upgrade() else { break };
            watcher.look(&shared, &mut noted);
            drop(shared);
            std::thread::sleep(LOOK_EVERY);
        }
    });
    if started.is_err() {
        note("The guard could not start its watch thread.");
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
    let pgid = fields.get(2)?.parse().ok()?;
    let start = fields.get(19)?.parse().ok()?;
    Some(Stat { state, ppid, pgid, start })
}

/// The process with this pid as it is now (None when it has ended).
fn proc_now(pid: i32) -> Option<Proc> {
    read_stat(pid).map(|s| Proc { pid, start: s.start, pgid: s.pgid })
}

/// The job number a process carries in its environment, when the tag belongs to this guard's mark.
fn tagged_job(pid: i32, mark: &str) -> Option<u64> {
    let environ = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{TAG}={mark}-");
    environ
        .split(|b| *b == 0)
        .find_map(|entry| std::str::from_utf8(entry).ok()?.strip_prefix(prefix.as_str())?.parse().ok())
}

// Counts the looks over the whole process table, and the stop rounds of the last stop, on this thread (tests only).
#[cfg(test)]
thread_local! {
    pub(crate) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static ROUNDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// True when a process has threads besides its main one (a zombie main thread keeps its entry in /proc/<pid>/task).
fn has_threads(pid: i32) -> bool {
    fs::read_dir(format!("/proc/{pid}/task")).is_ok_and(|entries| entries.count() > 1)
}

/// Every process that is alive, with its children and its job tags.
fn scan(mark: &str) -> Table {
    #[cfg(test)]
    SCANS.with(|count| count.set(count.get() + 1));
    let mut stats = HashMap::new();
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut jobs = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
            let Some(stat) = read_stat(pid) else { continue };
            // A program whose main thread has ended is a zombie while its other threads run: it still counts.
            if stat.state == 'X' || (stat.state == 'Z' && !has_threads(pid)) {
                continue;
            }
            if let Some(job) = tagged_job(pid, mark) {
                jobs.insert(pid, job);
            }
            children.entry(stat.ppid).or_default().push(pid);
            stats.insert(pid, stat);
        }
    }
    Table { stats, children, jobs }
}

impl Table {
    /// True when the process with this pid and start time is alive.
    fn same(&self, p: Proc) -> bool {
        self.stats.get(&p.pid).is_some_and(|s| s.start == p.start)
    }

    fn proc_of(&self, pid: i32) -> Option<Proc> {
        self.stats.get(&pid).map(|s| Proc { pid, start: s.start, pgid: s.pgid })
    }
}

/// One `Name: N kB` field of a /proc text, in bytes.
fn kb_field(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok())
        .map(|kb| kb * 1024)
}

/// The text of a /proc file that holds `key`: the program's own, or else one of its threads' (a program whose main thread
/// has ended has no memory of its own, but its threads share the memory).
fn proc_text(pid: i32, file: &str, key: &str) -> Option<String> {
    if let Some(text) = fs::read_to_string(format!("/proc/{pid}/{file}")).ok().filter(|t| t.contains(key)) {
        return Some(text);
    }
    let tasks = fs::read_dir(format!("/proc/{pid}/task")).ok()?;
    tasks.flatten().find_map(|task| fs::read_to_string(task.path().join(file)).ok().filter(|t| t.contains(key)))
}

/// The cheap memory of a program from its status, in bytes: anonymous pages, shared pages and swap. A shared page counts
/// for each program that maps it, so this is an upper estimate.
fn cheap_memory(text: &str) -> Option<u64> {
    Some(kb_field(text, "RssAnon:")? + kb_field(text, "RssShmem:").unwrap_or(0) + kb_field(text, "VmSwap:").unwrap_or(0))
}

/// The precise memory of a program from its smaps_rollup, in bytes: its share (PSS) of anonymous and shared pages and of
/// its swap. None when a field of it is missing.
fn precise_memory(text: &str) -> Option<u64> {
    Some(kb_field(text, "Pss_Anon:")? + kb_field(text, "Pss_Shmem:")? + kb_field(text, "SwapPss:").unwrap_or(0))
}

/// The cheap memory of a program, read from its status (see `cheap_memory`).
fn status_memory(pid: i32) -> Option<u64> {
    cheap_memory(&proc_text(pid, "status", "RssAnon:")?)
}

/// A program's memory: the cheap estimate, or the precise one when `precise` is set. Falls back to the estimate when the
/// precise one cannot be read.
fn pick(pid: i32, cheap: u64, precise: bool) -> u64 {
    if !precise {
        return cheap;
    }
    proc_text(pid, "smaps_rollup", "Pss_Anon:").and_then(|t| precise_memory(&t)).unwrap_or(cheap)
}

/// True when a job's cheap sum is over 80 % of its limit or of the total. Only then the precise memory is read: below
/// that, the cheap sum is an upper estimate that stays under the limit anyway.
fn near_limit(sum: u64, limit: u64, total: u64) -> bool {
    let over = |cap: u64| cap > 0 && u128::from(sum) * 10 > u128::from(cap) * 8;
    over(limit) || over(total)
}

/// A file, by its device and its number on that device.
type FileId = (u64, u64);

/// The file of a /proc/<pid>/maps or smaps header line ("from-to perms offset major:minor inode name"); None for a mapping
/// that is not a file.
fn map_file(line: &str) -> Option<FileId> {
    let mut fields = line.split_whitespace().skip(3);
    let (major, minor) = fields.next()?.split_once(':')?;
    let device = libc::makedev(u32::from_str_radix(major, 16).ok()?, u32::from_str_radix(minor, 16).ok()?);
    let inode = fields.next()?.parse::<u64>().ok()?;
    (inode != 0).then_some((device, inode))
}

/// The resident pages of each file in the mappings of a smaps text, in bytes: the mapping's Rss less its Anonymous part,
/// that is the file's own pages.
fn file_pages(text: &str) -> Vec<(FileId, u64)> {
    let mut out = Vec::new();
    let mut file: Option<FileId> = None;
    let (mut rss, mut anon): (u64, u64) = (0, 0);
    for line in text.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if first.contains('-') && !first.contains(':') {
            out.extend(file.map(|id| (id, rss.saturating_sub(anon) * 1024)));
            file = map_file(line);
            (rss, anon) = (0, 0);
        } else if let Some(kb) = line.strip_prefix("Rss:") {
            rss = kb.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        } else if let Some(kb) = line.strip_prefix("Anonymous:") {
            anon = kb.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
        }
    }
    out.extend(file.map(|id| (id, rss.saturating_sub(anon) * 1024)));
    out
}

/// The resident pages of each file in the members' mappings, in bytes (from smaps). Members hold the same pages, so per
/// file the largest value counts.
fn resident_files(members: &[Proc]) -> HashMap<FileId, u64> {
    let mut out: HashMap<FileId, u64> = HashMap::new();
    for p in members {
        let Ok(text) = fs::read_to_string(format!("/proc/{}/smaps", p.pid)) else { continue };
        for (id, bytes) in file_pages(&text) {
            let best = out.entry(id).or_insert(0);
            *best = (*best).max(bytes);
        }
    }
    out
}

/// The memfd and /dev/shm files a process holds open, with their blocks (their size on disk) in bytes.
fn held_files(pid: i32) -> Vec<(FileId, u64)> {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let target = fs::read_link(entry.path()).ok()?;
            let target = target.to_string_lossy();
            if !(target.starts_with("/memfd:") || target.starts_with("/dev/shm/")) {
                return None;
            }
            let meta = fs::metadata(entry.path()).ok()?;
            Some(((meta.dev(), meta.ino()), meta.blocks() * 512))
        })
        .collect()
}

/// The memory of a process's memfd and /dev/shm files, in bytes: each file once per job (`counted` keeps the files already
/// counted), its blocks less the pages of it that the job's mappings hold resident (those are in the programs' memory
/// already). Never under 0.
fn files_memory(files: &[(FileId, u64)], resident: &HashMap<FileId, u64>, counted: &mut HashSet<FileId>) -> u64 {
    files
        .iter()
        .filter(|(id, _)| counted.insert(*id))
        .map(|(id, blocks)| blocks.saturating_sub(resident.get(id).copied().unwrap_or(0)))
        .sum()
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

/// The programs of a job without control groups: its root programs, their descendants, the programs that carry the
/// job's tag (also after a double fork), and every program of the job at the last look that still has the same start
/// time (a program whose parent ended keeps belonging).
fn members(job: &JobRec, table: &Table) -> Vec<Proc> {
    let mut tracked = job.watch.lock();
    for pid in std::mem::take(&mut tracked.pending) {
        if let Some(p) = table.proc_of(pid) {
            tracked.roots.push(p);
        }
    }
    tracked.roots.retain(|p| table.same(*p));
    let mut set: Vec<Proc> = Vec::new();
    let tagged = table.jobs.iter().filter(|(_, id)| **id == job.id).filter_map(|(pid, _)| table.proc_of(*pid));
    for p in tracked.roots.iter().chain(tracked.seen.iter()).copied().chain(tagged) {
        // each program once, as it is now: it can have moved to another process group since the last look
        if table.same(p) && set.iter().all(|q| q.pid != p.pid) {
            set.extend(table.proc_of(p.pid));
        }
    }
    let mut next = 0;
    while next < set.len() {
        let parent = set[next].pid;
        for child in table.children.get(&parent).into_iter().flatten() {
            if set.iter().all(|p| p.pid != *child) {
                set.extend(table.proc_of(*child));
            }
        }
        next += 1;
    }
    tracked.seen = set.clone();
    set
}

/// The memory of each program of a job without control groups: its pages, and its files in /memfd: and /dev/shm (each file
/// once, with the first program that holds it). `limit` and `total` (the job's part of it) decide whether the precise memory is read.
fn watched_programs(members: Vec<Proc>, limit: u64, total: u64) -> Vec<Program> {
    let held: Vec<Vec<(FileId, u64)>> = members.iter().map(|p| held_files(p.pid)).collect();
    let resident = if held.iter().any(|files| !files.is_empty()) { resident_files(&members) } else { HashMap::new() };
    let mut counted = HashSet::new();
    let rows: Vec<(Proc, u64, u64)> = members
        .iter()
        .zip(&held)
        .filter_map(|(p, files)| Some((*p, status_memory(p.pid)?, files_memory(files, &resident, &mut counted))))
        .collect();
    let sum: u64 = rows.iter().map(|(_, cheap, files)| cheap + files).sum();
    let precise = near_limit(sum, limit, total);
    rows.into_iter()
        .map(|(p, cheap, files)| Program { pid: p.pid, start: p.start, mem: pick(p.pid, cheap, precise) + files })
        .collect()
}

/// The programs of a job with control groups: the pids its group and the groups inside it hold. Their memory is what the
/// kernel counts for the group; here only their pages are read, so no look over the whole computer is needed.
fn group_programs(dir: &Path, limit: u64, total: u64) -> Vec<Program> {
    let procs: Vec<(Proc, u64)> = groups::procs(dir)
        .into_iter()
        .filter_map(|pid| Some((proc_now(pid)?, status_memory(pid).unwrap_or(0))))
        .collect();
    let precise = near_limit(procs.iter().map(|(_, cheap)| cheap).sum(), limit, total);
    procs
        .into_iter()
        .map(|(p, cheap)| Program { pid: p.pid, start: p.start, mem: pick(p.pid, cheap, precise) })
        .collect()
}

/// Sends a signal to a program, when it is still the same one and never the factory, pid 0 or pid 1.
fn signal_if_same(p: Proc, signal: libc::c_int) -> bool {
    if p.pid <= 1 || p.pid == std::process::id() as i32 {
        return false;
    }
    let same = proc_now(p.pid).is_some_and(|now| now.start == p.start);
    // SAFETY: kill only sends a signal to a process that the check above found to be the same one.
    same && unsafe { libc::kill(p.pid, signal) } == 0
}

/// Stops programs that `find` returns, round by round. Each new program is stopped (SIGSTOP) at once, so that it cannot
/// start another. The looks go on until QUIET_LOOKS looks in a row find nothing new, or STOP_ROUNDS rounds, or
/// STOP_TIME. Then every process group of a program found gets SIGKILL (never the factory's own group, nor group 0 or 1),
/// and every program found gets SIGKILL too. The programs are waited for.
pub(crate) fn stop_found(find: &mut dyn FnMut() -> Vec<Proc>) {
    let started = Instant::now();
    let is_in = |list: &[Proc], p: &Proc| list.iter().any(|q| q.pid == p.pid && q.start == p.start);
    let mut known: Vec<Proc> = Vec::new();
    let mut quiet = 0;
    let mut rounds = 0;
    while quiet < QUIET_LOOKS && started.elapsed() < STOP_TIME {
        let fresh: Vec<Proc> = find().into_iter().filter(|p| !is_in(&known, p)).collect();
        if fresh.is_empty() {
            quiet += 1;
            std::thread::sleep(QUIET_GAP);
            continue;
        }
        quiet = 0;
        rounds += 1;
        for p in &fresh {
            signal_if_same(*p, libc::SIGSTOP);
        }
        known.extend(fresh);
        if rounds >= STOP_ROUNDS {
            break;
        }
    }
    #[cfg(test)]
    ROUNDS.with(|count| count.set(rounds));
    if known.is_empty() {
        return;
    }
    // SAFETY: getpgrp only reads the group of this process.
    let own_group = unsafe { libc::getpgrp() };
    let mut groups: Vec<i32> = known.iter().map(|p| p.pgid).collect();
    groups.retain(|g| *g > 1 && *g != own_group);
    groups.sort_unstable();
    groups.dedup();
    for group in groups {
        // SAFETY: killpg sends a signal to a group that a program we found leads.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    for p in &known {
        signal_if_same(*p, libc::SIGKILL);
    }
    // A program that started while the stop ran is not in the list yet: the looks go on and each new one is killed,
    // until a look finds none.
    for _ in 0..SWEEPS {
        let rest: Vec<Proc> = find().into_iter().filter(|p| !is_in(&known, p)).collect();
        if rest.is_empty() {
            break;
        }
        for p in &rest {
            signal_if_same(*p, libc::SIGKILL);
        }
        known.extend(rest);
    }
    wait_gone(&known, Duration::from_secs(2));
}

/// Stops a job's programs without control groups (see `stop_found`).
pub(crate) fn stop_all(rec: &JobRec, mark: &str) {
    stop_found(&mut || {
        drain_pipes(&mut rec.watch.lock());
        let table = scan(mark);
        members(rec, &table)
    });
}

/// Kills every program this user runs with the job tag of `mark`. Used for what an earlier factory left behind.
pub(crate) fn stop_marked(mark: &str) {
    // SAFETY: geteuid only reads the user number.
    let me = unsafe { libc::geteuid() };
    stop_found(&mut || {
        let table = scan(mark);
        table
            .jobs
            .keys()
            .filter(|pid| fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == me))
            .filter_map(|pid| table.proc_of(*pid))
            .collect()
    });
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
    /// the job has its own control group: the kernel stops its programs over the limit
    grouped: bool,
}

/// The job that uses the most memory, among those that pass `pick`; the first one of equal size.
fn largest_job(views: &[View], pick: impl Fn(&View) -> bool) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, v) in views.iter().enumerate() {
        if pick(v) && best.is_none_or(|b| v.used > views[b].used) {
            best = Some(i);
        }
    }
    best
}

impl Watcher {
    /// One look, and a panic in it is noted once (`noted`) and does not stop the watch.
    pub(crate) fn look(&mut self, shared: &Shared, noted: &mut bool) -> bool {
        match catch_unwind(AssertUnwindSafe(|| self.tick(shared))) {
            Ok(()) => false,
            Err(payload) => {
                if *noted {
                    return false;
                }
                *noted = true;
                let text = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic".to_string());
                note(format!("The guard's watch failed ({text}) and goes on; it will not say so again."));
                true
            }
        }
    }

    /// One look: the jobs' memory, the limits, and the computer's free memory.
    pub(crate) fn tick(&mut self, shared: &Shared) {
        let running: Vec<Arc<JobRec>> = shared.book.lock().running.clone();
        for job in &running {
            drain_pipes(&mut job.watch.lock());
        }
        let watched = |job: &JobRec| job.group.is_none() || shared.groups.is_none();
        // The process table is read only when a job has no control group: the groups know their own members.
        let table = if running.iter().any(|j| watched(j)) { Some(scan(&shared.mark)) } else { None };
        // Each job's part of the total: many jobs together can reach it while each is far below its own limit.
        let total = shared.book.lock().limits.total / running.len().max(1) as u64;
        let mut views = Vec::new();
        for job in running {
            let view = match (&job.group, shared.groups.is_some()) {
                (Some(dir), true) => {
                    if job.sync_oom() {
                        shared.note_stop(&job.label);
                    }
                    let programs = group_programs(dir, job.limit, total);
                    View { used: programs.iter().map(|p| p.mem).sum(), programs, job, grouped: true }
                }
                _ => {
                    let Some(table) = &table else { continue };
                    let programs = watched_programs(members(&job, table), job.limit, total);
                    let used: u64 = programs.iter().map(|p| p.mem).sum();
                    job.used.store(used, Ordering::Relaxed);
                    job.peak.fetch_max(used, Ordering::Relaxed);
                    View { job, programs, used, grouped: false }
                }
            };
            views.push(view);
        }
        self.enforce_limits(shared, &mut views);
        self.low_memory(shared, &mut views);
    }

    /// The jobs without a group: stops the largest program of a job over its limit, again and again until the job is under
    /// it; then the same for all the jobs together against the total. A program that was told to stop counts as gone.
    fn enforce_limits(&mut self, shared: &Shared, views: &mut [View]) {
        for view in views.iter_mut().filter(|v| !v.grouped && v.job.limit > 0) {
            while view.used > view.job.limit && stop_one(shared, view) {}
        }
        let total = shared.book.lock().limits.total;
        if total == 0 {
            return;
        }
        let all = |views: &[View]| -> u64 { views.iter().filter(|v| !v.grouped).map(|v| v.used).sum() };
        while all(views) > total {
            let Some(i) = largest_job(views, |v| !v.grouped && !v.programs.is_empty()) else { break };
            if !stop_one(shared, &mut views[i]) {
                break;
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
        if let Some(i) = largest_job(views, |v| !v.programs.is_empty()) {
            stop_one(shared, &mut views[i]);
        }
    }
}

/// Stops the largest program of a view's job. It leaves the view at once, with its memory: whether the signal reached it
/// or it had ended already. True when there was a program to stop.
fn stop_one(shared: &Shared, v: &mut View) -> bool {
    let Some(p) = largest(&v.programs) else { return false };
    let killed = signal_if_same(Proc { pid: p.pid, start: p.start, pgid: 0 }, libc::SIGKILL);
    v.used = v.used.saturating_sub(p.mem);
    v.programs.retain(|q| q.pid != p.pid);
    if killed {
        v.job.stops.fetch_add(1, Ordering::Relaxed);
        shared.note_stop(&v.job.label);
    }
    true
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
