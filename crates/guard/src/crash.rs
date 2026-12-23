//! One factory per runs folder, and a note when the last one was stopped without warning.
//!
//! The note is `runs/factory.lock`: the lock is on this file, and the note is written in place (never replaced). It holds
//! `{"pid", "address", "started_at", "seen_at", "clean", "jobs", "mark"}`. `jobs` is the folder of the jobs' control
//! groups (null without control groups), `mark` is the tag of the factory's programs.
use crate::{groups, queue, watch, Place};
use factory_core::util::now;
use factory_core::{Error, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::UNIX_EPOCH;

const LOCK_FILE: &str = "factory.lock";
const CGROUP_ROOT: &str = "/sys/fs/cgroup/";
const SCOPE_PREFIX: &str = "analog-chip-factory-";
const SCOPE_SUFFIX: &str = ".scope";

/// Held while the factory runs. Dropping it says that the factory stopped as it should.
pub struct RunLock {
    file: File,
    pid: u32,
    address: String,
    started_at: f64,
    jobs: Option<String>,
    mark: String,
    /// the real path of the runs folder, and the device and inode of the lock file: a copy of the folder has other ones
    folder: String,
    inode: (u64, u64),
    /// field 22 of /proc/self/stat: tells this process from a later process with the same pid
    pid_started: u64,
}

/// How the factory before this one ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LastEnd {
    /// it stopped as it should
    Clean,
    /// no factory that writes a note has worked in this folder: this is the first one, or the one before was in Python
    NoNote,
    /// it was cut off; `last_seen` is the last time it is known to have run (unix time)
    CutOff { last_seen: f64 },
}

impl RunLock {
    /// Error::Invalid when another factory works in this folder: the text says where its website is. When the note of an
    /// earlier factory says it was cut off, what that factory left running is stopped first, while the lock is held.
    pub fn take(runs_dir: &Path, address: &str, place: &Place) -> Result<(RunLock, LastEnd)> {
        fs::create_dir_all(runs_dir).map_err(|e| folder_error(runs_dir, e))?;
        let path = runs_dir.join(LOCK_FILE);
        let had_note = fs::metadata(&path).is_ok();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| folder_error(runs_dir, e))?;
        if !lock_exclusive(&file) {
            return Err(Error::invalid(busy_text(&path)));
        }
        let folder = fs::canonicalize(runs_dir).map_err(io_error)?.display().to_string();
        let meta = file.metadata().map_err(io_error)?;
        let last = last_end(&path, had_note);
        if let LastEnd::CutOff { .. } = last {
            stop_left_over(&path, &folder, (meta.dev(), meta.ino()));
        }
        let jobs = match place {
            Place::Groups(jobs) => Some(jobs.display().to_string()),
            Place::Watch => None,
        };
        let lock = RunLock {
            file,
            pid: std::process::id(),
            address: address.to_string(),
            started_at: now(),
            jobs,
            mark: queue::process_mark().to_string(),
            folder,
            inode: (meta.dev(), meta.ino()),
            pid_started: process_started(),
        };
        lock.write(false).map_err(io_error)?;
        Ok((lock, last))
    }

    /// Notes that the factory still runs. Called about once a minute.
    pub fn beat(&self) {
        let _ = self.write(false);
    }

    /// Writes the note in place, from the start, and cuts off what is left over. The file is never empty while it is
    /// written: a cut in between leaves the old text or the new one, never nothing.
    fn write(&self, clean: bool) -> std::io::Result<()> {
        let text = json!({
            "pid": self.pid,
            "address": self.address,
            "started_at": self.started_at,
            "seen_at": now(),
            "clean": clean,
            "jobs": self.jobs,
            "mark": self.mark,
            "folder": self.folder,
            "inode": [self.inode.0, self.inode.1],
            "pid_started": self.pid_started,
        })
        .to_string();
        let mut file = &self.file;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(text.as_bytes())?;
        file.set_len(text.len() as u64)?;
        file.sync_data()
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        // A panic is no clean end: the factory was cut off.
        let _ = self.write(!std::thread::panicking());
        // Said aloud, because closing the file is not enough: a program that is just being started holds a copy of it.
        // SAFETY: flock only gives back the lock on this open file.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Field 22 of /proc/self/stat: when this process started.
fn process_started() -> u64 {
    let text = fs::read_to_string("/proc/self/stat").unwrap_or_default();
    text.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19)?.parse().ok()).unwrap_or(0)
}

fn io_error(err: std::io::Error) -> Error {
    Error::other(err.to_string())
}

/// The runs folder cannot be written: the sentence names it, so a person knows where to look.
fn folder_error(folder: &Path, err: std::io::Error) -> Error {
    Error::other(format!("The factory can't write in {}: {err}.", folder.display()))
}

/// Tries to lock the file without waiting. False when another process holds it.
fn lock_exclusive(file: &File) -> bool {
    // SAFETY: flock only takes or refuses a lock on this open file.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// The text for a folder whose factory is still running: its address and pid, from its note.
fn busy_text(path: &Path) -> String {
    let note: Value = fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let address = note["address"].as_str().unwrap_or("?");
    let pid = note["pid"].as_i64().map_or("?".to_string(), |p| p.to_string());
    format!("The factory already works in this folder: {address} (process {pid}). Use its website, or stop it first.")
}

/// How the factory that wrote the note ended. An empty or unreadable note is a factory that was cut off.
fn last_end(path: &Path, had_note: bool) -> LastEnd {
    if !had_note {
        return LastEnd::NoNote;
    }
    let Ok(bytes) = fs::read(path) else { return LastEnd::CutOff { last_seen: modified(path) } };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return LastEnd::CutOff { last_seen: modified(path) };
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(note) if note.is_object() => {
            if note["clean"].as_bool() == Some(true) {
                LastEnd::Clean
            } else {
                let last_seen = note["seen_at"].as_f64().unwrap_or_else(|| modified(path));
                LastEnd::CutOff { last_seen }
            }
        }
        _ => LastEnd::CutOff { last_seen: modified(path) },
    }
}

/// Stops what the cut off factory left running: the cgroup of its jobs (only when the folder has the shape of one of
/// ours), and every program of this user that carries its tag.
///
/// Nothing is stopped for a copy of the runs folder (other folder or other lock file), nor while the factory of the note
/// still lives. A note from before these checks (no folder, inode or start time) counts only when its pid is gone.
fn stop_left_over(path: &Path, folder: &str, inode: (u64, u64)) {
    let Ok(text) = fs::read_to_string(path) else { return };
    let Ok(old) = serde_json::from_str::<Value>(&text) else { return };
    if !old.is_object() || !left_over_is_ours(&old, folder, inode) {
        return;
    }
    if let Some(jobs) = old["jobs"].as_str() {
        if is_jobs_folder(jobs) {
            let _ = fs::write(Path::new(jobs).join("cgroup.kill"), "1");
            let _ = groups::wait_empty(Path::new(jobs), std::time::Duration::from_secs(2));
        }
    }
    if let Some(mark) = old["mark"].as_str() {
        if !mark.is_empty() && mark.chars().all(|c| c.is_ascii_alphanumeric()) {
            watch::stop_marked(mark);
        }
    }
}

/// True when the note belongs to the folder and the lock file that this factory took, and its factory is gone.
fn left_over_is_ours(old: &Value, folder: &str, inode: (u64, u64)) -> bool {
    let pid = old["pid"].as_i64().unwrap_or(0);
    let Some(started) = old["pid_started"].as_u64() else {
        return !process_exists(pid);
    };
    if old["folder"].as_str() != Some(folder) || old["inode"] != json!([inode.0, inode.1]) {
        return false;
    }
    !process_started_is(pid, started)
}

/// True when the process with this pid started at `started` (field 22 of its stat).
fn process_started_is(pid: i64, started: u64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|t| t.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19)?.parse::<u64>().ok()))
        == Some(started)
}

fn process_exists(pid: i64) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
}

/// True for the jobs/ folder of a factory's own scope: under /sys/fs/cgroup, the last part `jobs`, and its parent a scope
/// named analog-chip-factory-<pid>.scope.
fn is_jobs_folder(path: &str) -> bool {
    if !path.starts_with(CGROUP_ROOT) || path.split('/').any(|part| part == "..") {
        return false;
    }
    let folder = Path::new(path);
    let is_jobs = folder.file_name().is_some_and(|n| n == "jobs");
    let scope = folder.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str());
    is_jobs && scope.is_some_and(|n| n.starts_with(SCOPE_PREFIX) && n.ends_with(SCOPE_SUFFIX))
}

/// The modification time of a file, as unix seconds (0 when unknown).
fn modified(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
#[path = "crash_tests.rs"]
mod tests;
