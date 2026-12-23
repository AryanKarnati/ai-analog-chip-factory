//! One factory per runs folder, and a note when the last one was stopped without warning.
use factory_core::util::now;
use factory_core::{Error, Result};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::UNIX_EPOCH;

const LOCK_FILE: &str = "factory.lock";

/// Held while the factory runs. Dropping it says that the factory stopped as it should.
pub struct RunLock {
    file: File,
    pid: u32,
    address: String,
    started_at: f64,
}

/// How the factory before this one ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LastEnd {
    /// it stopped as it should, or there was none
    Clean,
    /// it was cut off; `last_seen` is the last time it is known to have run (unix time)
    CutOff { last_seen: f64 },
}

impl RunLock {
    /// Error::Invalid when another factory works in this folder: the text says where its website is.
    pub fn take(runs_dir: &Path, address: &str) -> Result<(RunLock, LastEnd)> {
        fs::create_dir_all(runs_dir).map_err(io_error)?;
        let path = runs_dir.join(LOCK_FILE);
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
        let last = last_end(&path);
        let lock = RunLock { file, pid: std::process::id(), address: address.to_string(), started_at: now() };
        lock.write(false).map_err(io_error)?;
        Ok((lock, last))
    }

    /// Notes that the factory still runs. Called about once a minute.
    pub fn beat(&self) {
        let _ = self.write(false);
    }

    /// Writes the note in place: the lock is on this file, so the file is never replaced.
    fn write(&self, clean: bool) -> std::io::Result<()> {
        let text = json!({
            "pid": self.pid,
            "address": self.address,
            "started_at": self.started_at,
            "seen_at": now(),
            "clean": clean,
        })
        .to_string();
        let mut file = &self.file;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(text.as_bytes())?;
        file.flush()
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = self.write(true);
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

/// How the factory that wrote the note ended. An empty or missing note means there was none.
fn last_end(path: &Path) -> LastEnd {
    let Ok(bytes) = fs::read(path) else { return LastEnd::Clean };
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return LastEnd::Clean;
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
