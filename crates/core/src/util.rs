//! Small helpers: time, checksums, random names, a signal that threads can wait on, and where things are on the disk.

use parking_lot::{Condvar, Mutex};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The unix time in seconds, as Python's `time.time()`.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A flag that one thread sets and others see or wait for (Python's `threading.Event`). It is never cleared.
#[derive(Debug, Default)]
pub struct Signal {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    pub fn new() -> Signal {
        Signal::default()
    }
    pub fn set(&self) {
        *self.set.lock() = true;
        self.changed.notify_all();
    }
    pub fn is_set(&self) -> bool {
        *self.set.lock()
    }
    /// Waits until the signal is set, at most `seconds`. True when it is set.
    pub fn wait(&self, seconds: f64) -> bool {
        let until = Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 1e9));
        let mut set = self.set.lock();
        while !*set {
            if self.changed.wait_until(&mut set, until).timed_out() {
                break;
            }
        }
        *set
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// The sha256 of a file, read in pieces: a layout can be larger than the memory a program may use.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut piece = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut piece)?;
        if n == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&piece[..n]);
    }
}

fn secret_bytes<const K: usize>() -> [u8; K] {
    let mut bytes = [0u8; K];
    getrandom::fill(&mut bytes).expect("the operating system gives random bytes");
    bytes
}

/// `secrets.token_hex(n)`: 2n characters nobody can guess. n is at most 32.
pub fn token_hex(n: usize) -> String {
    hex(&secret_bytes::<32>()[..n.min(32)])
}

/// `secrets.randbelow(n)`: a secret whole number from 0 up to n (n itself never).
pub fn secret_below(n: u64) -> u64 {
    assert!(n > 0);
    let limit = u64::MAX - u64::MAX % n;       // the few numbers above it would make some answers more likely
    loop {
        let x = u64::from_le_bytes(secret_bytes());
        if x < limit {
            return x % n;
        }
    }
}

// ───────────────────────── where things are ─────────────────────────

/// The repository: $FACTORY_ROOT, else the first folder above this program (or above the current folder) that holds the
/// blueprint, else the folder this program was built in.
pub fn repo_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(root) = std::env::var_os("FACTORY_ROOT") {
            return PathBuf::from(root);
        }
        let starts = [std::env::current_exe().ok(), std::env::current_dir().ok()];
        for start in starts.into_iter().flatten() {
            if let Some(found) = start.ancestors().find(|p| p.join("parallel/src/data.json").is_file()) {
                return found.to_path_buf();
            }
        }
        let built = Path::new(env!("CARGO_MANIFEST_DIR"));
        built.parent().and_then(Path::parent).unwrap_or(built).to_path_buf()
    })
}

pub fn blueprint_json() -> PathBuf {
    repo_root().join("parallel/src/data.json")
}
/// The orders' folder, with the database.
pub fn default_runs_dir() -> PathBuf {
    repo_root().join("runs")
}
/// The Python files that agents and tests run: made.py, check_text.py, the built-in tools and the launchers.
pub fn assets_dir() -> PathBuf {
    repo_root().join("assets")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_signal_wakes_the_one_who_waits() {
        let signal = Arc::new(Signal::new());
        assert!(!signal.wait(0.01));
        let other = signal.clone();
        let t = std::thread::spawn(move || other.wait(10.0));
        signal.set();
        assert!(t.join().unwrap() && signal.is_set() && signal.wait(0.0));
    }

    #[test]
    fn checksums_and_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(sha256_file(&path).unwrap(), sha256_hex(b"abc"));
        assert_eq!(token_hex(3).len(), 6);
        assert_ne!(token_hex(8), token_hex(8));
        assert!((0..200).all(|_| secret_below(7) < 7));
    }

    #[test]
    fn the_repository_is_found() {
        assert!(blueprint_json().is_file());
    }
}
