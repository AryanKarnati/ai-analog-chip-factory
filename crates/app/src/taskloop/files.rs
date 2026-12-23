//! Small file helpers of the task loop.

use factory_agents::testrun::Files;
use factory_core::contracts::RESERVED_NAMES;
use factory_core::py;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const SCAN_CHUNK: usize = 1 << 20;
/// A ruler's file in a council question: at most this many characters (§5.5 A).
const TEXT_HEAD: usize = 3000;
/// The factory's own file beside every test: never a part of a test (§5.5 Y).
pub(crate) const MADE: &str = "made.py";

/// Writes a value as JSON that a person can read, and makes the folder.
pub(crate) fn dump(path: &Path, value: &Value) -> io::Result<()> {
    write(path, &py::dumps_with(value, py::Style { sort_keys: false, ascii: false, indent: Some(1) }))
}

pub(crate) fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, text)
}

pub(crate) fn write_files(folder: &Path, files: &Files, read_only: bool) -> io::Result<()> {
    for (name, text) in files {
        let target = folder.join(name);
        write(&target, text)?;
        if read_only {
            make_read_only(&target)?;
        }
    }
    Ok(())
}

/// Copies a file to a place whose folder may be missing, and makes the copy read-only.
pub(crate) fn copy_read_only(from: &Path, to: &Path) -> io::Result<()> {
    copy(from, to)?;
    make_read_only(to)
}

/// Copies what is in the file, not its rights.
pub(crate) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    io::copy(&mut fs::File::open(from)?, &mut fs::File::create(to)?).map(|_| ())
}

fn make_read_only(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o444))
}

/// Every file under a folder that `keep` wants, sorted by path. Links are neither followed nor listed.
pub(crate) fn walk(folder: &Path, keep: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open = vec![folder.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() => open.push(path),
                Ok(t) if t.is_file() && keep(&path) => found.push(path),
                _ => {}
            }
        }
    }
    found.sort();       // paths compare part by part, as Python's do
    found
}

/// The test files a checker left: every .py file under the folder by relative path, without made.py.
pub(crate) fn test_files(folder: &Path) -> Files {
    let mut out = Files::new();
    for path in walk(folder, &|p| p.extension().is_some_and(|e| e == "py")) {
        let (Ok(rel), Ok(bytes)) = (path.strip_prefix(folder), fs::read(&path)) else { continue };
        let name = rel.to_string_lossy().into_owned();
        if name != MADE {
            out.insert(name, String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    out
}

/// Empties the folder, or makes it.
pub(crate) fn reset(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::create_dir_all(folder)
}

/// True if any needle occurs in the file. Reads in pieces, so a long transcript is still scanned in full.
pub(crate) fn file_has(path: &Path, needles: &[impl AsRef<[u8]>]) -> io::Result<bool> {
    let longest = needles.iter().map(|n| n.as_ref().len()).max().unwrap_or(0);
    let mut file = fs::File::open(path)?;
    let mut buf: Vec<u8> = Vec::with_capacity(SCAN_CHUNK + longest);
    loop {
        if file.by_ref().take(SCAN_CHUNK as u64).read_to_end(&mut buf)? == 0 {
            return Ok(false);
        }
        if needles.iter().any(|n| factory_engine::contains(&buf, n.as_ref())) {
            return Ok(true);
        }
        let tail = buf.len().saturating_sub(longest.saturating_sub(1));
        buf.drain(..tail);
    }
}

/// A plain number's name: not one the factory keeps for itself, not a case, no folder in it.
pub(crate) fn is_number_name(name: &str) -> bool {
    !RESERVED_NAMES.contains(&name) && !name.contains('/')
}

/// A file name as the maker listed it, as a path under outputs/ (§5.5 M). None when it is empty, absolute or has '..'.
pub(crate) fn rel_name(name: &str) -> Option<String> {
    let text = name.strip_prefix("outputs/").unwrap_or(name);
    let plain = !text.is_empty() && !text.split('/').any(|p| matches!(p, "" | "." | ".."));
    plain.then(|| text.to_string())
}

/// A regular file under the folder (not a link, not outside it), by its real path, or None.
pub(crate) fn inside(folder: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty() {
        return None;
    }
    let target = folder.join(rel);
    if target.is_symlink() {
        return None;
    }
    let real = target.canonicalize().ok()?;
    (real.starts_with(folder.canonicalize().ok()?) && real.is_file()).then_some(real)
}

/// The first TEXT_HEAD characters of a file, or "" when it cannot be read.
pub(crate) fn head_of(path: Option<&Path>) -> String {
    let mut bytes = Vec::new();
    let read = path.filter(|p| p.is_file()).and_then(|p| fs::File::open(p).ok())
        .map(|f| f.take(4 * TEXT_HEAD as u64 + 4).read_to_end(&mut bytes));
    if read.is_none_or(|r| r.is_err()) {
        return String::new();
    }
    py::head(&String::from_utf8_lossy(&bytes), TEXT_HEAD).to_string()
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
