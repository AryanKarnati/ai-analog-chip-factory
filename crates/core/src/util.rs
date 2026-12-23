//! Small helpers: time, checksums, random names, a signal that threads can wait on, and where things are on the disk.

use parking_lot::{Condvar, Mutex};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The error for a file or folder the factory cannot write, in words a person can act on.
pub fn cannot_write(path: &std::path::Path, err: &std::io::Error) -> crate::Error {
    let reason = match err.kind() {
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        std::io::ErrorKind::AlreadyExists => "a file is in its way".to_string(),
        _ => err.to_string(),
    };
    crate::Error::other(format!("The factory cannot write to {}: {reason}.", path.display()))
}

/// The unix time in seconds, as Python's `time.time()`.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// One line for the person at the terminal. When the terminal is closed nothing happens: `eprintln!` would panic then.
pub fn note(line: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// True when whoever started the factory said that it goes on after its terminal is closed (`nohup`). Ask before anything
/// catches the signal.
pub fn outlives_terminal() -> bool {
    // SAFETY: without a new action, sigaction only reads the present one into `now`, which is large enough for it.
    unsafe {
        let mut now: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut now) == 0 && now.sa_sigaction == libc::SIG_IGN
    }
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

// ───────────────────────── paths ─────────────────────────

/// The path with every link followed, as Python's `os.path.realpath`: `..` is applied to what the links before it led to, a
/// part that does not exist stays as it is, and a circle of links is left alone from where it starts. Always absolute.
pub fn realpath(path: &Path) -> PathBuf {
    let start = if path.is_absolute() { PathBuf::from("/") } else { std::env::current_dir().unwrap_or_else(|_| "/".into()) };
    plain_path(&follow(start, path, &mut HashMap::new()).0)
}

/// The path without `.`, `..` and doubled slashes, worked out on the text alone, as Python's `os.path.abspath`.
pub fn plain_path(path: &Path) -> PathBuf {
    let mut out = if path.is_absolute() { PathBuf::from("/") } else { std::env::current_dir().unwrap_or_else(|_| "/".into()) };
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

/// Follows `rest` from `path`. False when it ran into a circle of links. `seen`: per link where it led (None: not known yet).
fn follow(mut path: PathBuf, rest: &Path, seen: &mut HashMap<PathBuf, Option<PathBuf>>) -> (PathBuf, bool) {
    let mut parts = rest.components();
    while let Some(part) = parts.next() {
        let name = match part {
            Component::Normal(name) => name,
            Component::ParentDir => {
                path.pop();
                continue;
            }
            Component::RootDir => {
                path = PathBuf::from("/");
                continue;
            }
            Component::CurDir | Component::Prefix(_) => continue,
        };
        let next = path.join(name);
        let Ok(target) = std::fs::read_link(&next) else {
            path = next;        // no link, or nothing is there
            continue;
        };
        match seen.get(&next) {
            Some(Some(known)) => {
                path = known.clone();
                continue;
            }
            Some(None) => return (next.join(parts.as_path()), false),
            None => {}
        }
        seen.insert(next.clone(), None);
        let (led, whole) = follow(path, &target, seen);
        if !whole {
            return (led.join(parts.as_path()), false);
        }
        seen.insert(next, Some(led.clone()));
        path = led;
    }
    (path, true)
}

/// Removes a file or a folder with all that is in it, as far as that goes: what cannot be removed is passed over, and a folder
/// that was locked (chmod) is opened first. Links are removed, never followed. Call it when no program works in there any more.
pub fn remove_tree(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if !meta.is_dir() {
        let _ = std::fs::remove_file(path);
        return;
    }
    if meta.permissions().mode() & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        remove_tree(&entry.path());
    }
    let _ = std::fs::remove_dir(path);
}

/// Free bytes for a normal user, and all bytes, of the disk that holds `path`. None when it cannot be asked.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `name` is a C string that outlives the call, and `stat` is read only after the call said that it filled it.
    let stat = unsafe { (libc::statvfs(name.as_ptr(), stat.as_mut_ptr()) == 0).then(|| stat.assume_init())? };
    Some((stat.f_bavail * stat.f_frsize, stat.f_blocks * stat.f_frsize))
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

    /// Python's os.path.realpath and abspath on 2,400 paths through random links, circles and dangling ones among them.
    #[test]
    fn paths_resolve_as_in_python() {
        let dir = tempfile::tempdir().unwrap();
        let mut dice = crate::pyrandom::Random::from_text("paths");
        let mut asked: Vec<String> = Vec::new();
        for tree in 0..6 {
            let base = dir.path().canonicalize().unwrap().join(format!("tree{tree}"));
            for folder in ["a", "a/b", "c", "c/d/e"] {
                std::fs::create_dir_all(base.join(folder)).unwrap();
            }
            let parts = ["a", "b", "c", "d", "l0", "l1", "l2", "l3", "l4", "l5", "..", ".", "gone"];
            for n in 0..6 {
                let steps = 1 + dice.below(3);
                let mut target = (0..steps).map(|_| *dice.choice(&parts)).collect::<Vec<_>>().join("/");
                if dice.below(3) == 0 {
                    target = format!("{}/{target}", base.display());
                }
                std::os::unix::fs::symlink(target, base.join(dice.choice(&["", "", "a", "c"])).join(format!("l{n}"))).unwrap();
            }
            asked.extend((0..400).map(|_| {
                let tail = (0..4).map(|_| *dice.choice(&parts)).collect::<Vec<_>>().join("/");
                format!("{}/{}{tail}", base.display(), dice.choice(&["", "", "a/", "c/"]))
            }));
        }
        let code = "import json,os,sys; p=json.load(sys.stdin); print(json.dumps([[os.path.realpath(x), os.path.abspath(x)] for x in p]))";
        let mut child = std::process::Command::new("python3")
            .args(["-I", "-c", code]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), serde_json::to_string(&asked).unwrap().as_bytes()).unwrap();
        let said: Vec<[String; 2]> = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        for (path, [real, plain]) in asked.iter().zip(&said) {
            assert_eq!(realpath(Path::new(path)).to_str().unwrap(), real, "realpath of {path}");
            assert_eq!(plain_path(Path::new(path)).to_str().unwrap(), plain, "abspath of {path}");
        }
        let moved = said.iter().filter(|[real, plain]| real != plain).count();
        assert!(said.len() == 2400 && moved > 400, "the links must matter: {moved}");
        assert_eq!(realpath(Path::new("/usr//lib/.//")), realpath(Path::new("/usr/lib")));
    }

    #[test]
    fn a_locked_folder_is_removed_and_links_are_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (tree, other) = (dir.path().join("tree"), dir.path().join("other"));
        std::fs::create_dir_all(tree.join("locked/deep")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("keep.txt"), "x").unwrap();
        std::fs::write(tree.join("locked/deep/f"), "x").unwrap();
        std::os::unix::fs::symlink(&other, tree.join("locked/link")).unwrap();
        for folder in ["locked/deep", "locked"] {
            std::fs::set_permissions(tree.join(folder), std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        remove_tree(&tree);
        assert!(!tree.exists() && other.join("keep.txt").is_file());
        remove_tree(&tree);     // nothing there: nothing happens
    }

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
