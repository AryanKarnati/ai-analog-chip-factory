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
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

const LOCK_FILE: &str = "factory.lock";
const CGROUP_ROOT: &str = "/sys/fs/cgroup/";
const SCOPE_PREFIX: &str = "analog-chip-factory-";
const SCOPE_SUFFIX: &str = ".scope";

/// Held while the factory runs. Dropping it says that the factory stopped as it should, but only after `started`: a start
/// that fails before the crash was dealt with (a database that cannot be read, a full disk) must leave the note as cut off,
/// or the next start would let the live orders of the crashed factory go on without a person.
pub struct RunLock {
    file: File,
    pid: u32,
    address: String,
    started_at: f64,
    jobs: Option<String>,
    mark: String,
    started: AtomicBool,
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
        fs::create_dir_all(runs_dir).map_err(io_error)?;
        let path = runs_dir.join(LOCK_FILE);
        let had_note = fs::metadata(&path).is_ok();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(io_error)?;
        if !lock_exclusive(&file) {
            return Err(Error::invalid(busy_text(&path)));
        }
        let last = last_end(&path, had_note);
        if let LastEnd::CutOff { .. } = last {
            stop_left_over(&path);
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
            started: AtomicBool::new(false),
        };
        lock.write(false).map_err(io_error)?;
        Ok((lock, last))
    }

    /// Notes that the factory still runs. Called about once a minute.
    pub fn beat(&self) {
        let _ = self.write(false);
    }

    /// Called once the crash of the factory before (if there was one) is dealt with: its live orders are paused in the
    /// database. Only then may the drop write "clean". Until this is called the note stays "clean": false, so a start that
    /// fails later is seen as a cut off start too.
    pub fn started(&self) {
        self.started.store(true, Ordering::SeqCst);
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
        // A panic is no clean end: the factory was cut off. Nor is a start that never got past the crash (see `started`).
        let clean = self.started.load(Ordering::SeqCst) && !std::thread::panicking();
        let _ = self.write(clean);
        // Said aloud, because closing the file is not enough: a program that is just being started holds a copy of it.
        // SAFETY: flock only gives back the lock on this open file.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn io_error(err: std::io::Error) -> Error {
    Error::other(err.to_string())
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
fn stop_left_over(path: &Path) {
    let Ok(text) = fs::read_to_string(path) else { return };
    let Ok(note) = serde_json::from_str::<Value>(&text) else { return };
    if let Some(jobs) = note["jobs"].as_str() {
        if is_jobs_folder(jobs) {
            let _ = fs::write(Path::new(jobs).join("cgroup.kill"), "1");
            let _ = groups::wait_empty(Path::new(jobs), std::time::Duration::from_secs(2));
        }
    }
    if let Some(mark) = note["mark"].as_str() {
        if !mark.is_empty() && mark.chars().all(|c| c.is_ascii_alphanumeric()) {
            watch::stop_marked(mark);
        }
    }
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
