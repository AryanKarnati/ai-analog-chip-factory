//! The control groups (3.2). Plain files of cgroup v2: every change is a file write, every reading a file read.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SERVER: &str = "server";
const JOBS: &str = "jobs";
const SERVER_CPU_WEIGHT: &str = "200";
const JOB_PIDS_MAX: &str = "1024";

/// Makes the factory's groups inside `base`, the group systemd gave the factory: server/ holds the factory itself,
/// jobs/ holds one group per job. Moves this process into server/, then hands the memory, pid and cpu controllers on.
/// Returns the jobs/ folder.
pub fn set_up(base: &Path) -> io::Result<PathBuf> {
    let server = base.join(SERVER);
    let jobs = base.join(JOBS);
    fs::create_dir_all(&server)?;
    fs::create_dir_all(&jobs)?;
    // A process may not sit in a group that hands controllers on, so the factory moves out first.
    fs::write(server.join("cgroup.procs"), std::process::id().to_string())?;
    let _ = fs::write(server.join("cpu.weight"), SERVER_CPU_WEIGHT);
    let offered = fs::read_to_string(base.join("cgroup.controllers"))?;
    let has = |controller: &str| offered.split_whitespace().any(|c| c == controller);
    hand_on(base, "memory")?;
    if has("pids") {
        let _ = hand_on(base, "pids");
    }
    if has("cpu") {
        let _ = hand_on(base, "cpu");
    }
    hand_on(&jobs, "memory")?;
    if has("pids") {
        let _ = hand_on(&jobs, "pids");
    }
    Ok(jobs)
}

fn hand_on(dir: &Path, controller: &str) -> io::Result<()> {
    fs::write(dir.join("cgroup.subtree_control"), format!("+{controller}"))
}

/// The limit on all jobs together: memory.max of jobs/, and no swap, so that a program over its limit is stopped at
/// once.
pub fn set_total(jobs: &Path, total: u64) -> io::Result<()> {
    fs::write(jobs.join("memory.max"), total.to_string())?;
    fs::write(jobs.join("memory.swap.max"), "0")
}

/// Makes the group of one job with its own limit. When the limit cannot be set, the group is removed again.
pub fn make_job(jobs: &Path, id: u64, per_job: u64) -> io::Result<PathBuf> {
    let dir = jobs.join(format!("job-{id}"));
    fs::create_dir(&dir)?;
    let limited = fs::write(dir.join("memory.max"), per_job.to_string())
        .and_then(|()| fs::write(dir.join("memory.swap.max"), "0"));
    if let Err(err) = limited {
        let _ = fs::remove_dir(&dir);
        return Err(err);
    }
    let _ = fs::write(dir.join("pids.max"), JOB_PIDS_MAX);
    Ok(dir)
}

/// The file a command's child writes "0" to, to join the group. Opened before the spawn.
pub fn join_file(dir: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).open(dir.join("cgroup.procs"))
}

/// Stops every program in the group and in the groups inside it. cgroup.kill goes first; on this kernel it can leave a
/// program whose main thread has ended, so every pid still listed is then killed too, until the group is empty (2 s at
/// most).
pub fn kill_all(dir: &Path) {
    let _ = fs::write(dir.join("cgroup.kill"), "1");
    // SAFETY: getpid only reads the number of this process.
    let me = unsafe { libc::getpid() };
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let live: Vec<i32> = procs(dir).into_iter().filter(|pid| *pid > 1 && *pid != me).collect();
        if live.is_empty() || Instant::now() >= until {
            return;
        }
        for pid in live {
            // SAFETY: kill only sends a signal; pid 0 and 1 and this process were left out above.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the group holds no program. True when it is empty (or gone) within `within`.
pub fn wait_empty(dir: &Path, within: Duration) -> bool {
    let until = Instant::now() + within;
    loop {
        match fs::read_to_string(dir.join("cgroup.events")) {
            Err(_) => return true,
            Ok(text) if text.lines().any(|line| line == "populated 0") => return true,
            Ok(_) => {}
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The group and every group a program made inside it, the deepest first.
pub fn tree(dir: &Path) -> Vec<PathBuf> {
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    collect(&entry.path(), out);
                }
            }
        }
        out.push(dir.to_path_buf());
    }
    let mut out = Vec::new();
    collect(dir, &mut out);
    out
}

/// Removes a group and the groups inside it, the deepest first. True when all are gone; a group that still holds a
/// program is kept for a later try.
pub fn remove(dir: &Path) -> bool {
    tree(dir).iter().all(|d| match fs::remove_dir(d) {
        Ok(()) => true,
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    })
}

/// The memory the group uses now, in bytes.
pub fn current(dir: &Path) -> u64 {
    read_number(&dir.join("memory.current"))
}

/// The most memory the group used at once, in bytes.
pub fn peak(dir: &Path) -> u64 {
    read_number(&dir.join("memory.peak"))
}

/// How many programs the kernel stopped for memory in the group.
pub fn oom_kills(dir: &Path) -> u64 {
    let Ok(text) = fs::read_to_string(dir.join("memory.events")) else { return 0 };
    text.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            (key == "oom_kill").then(|| value.trim().parse::<u64>().ok())?
        })
        .unwrap_or(0)
}

/// The pids of the programs in the group and in the groups inside it.
pub fn procs(dir: &Path) -> Vec<i32> {
    tree(dir)
        .iter()
        .filter_map(|d| fs::read_to_string(d.join("cgroup.procs")).ok())
        .flat_map(|text| text.lines().filter_map(|line| line.trim().parse::<i32>().ok()).collect::<Vec<_>>())
        .collect()
}

fn read_number(path: &Path) -> u64 {
    fs::read_to_string(path).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
