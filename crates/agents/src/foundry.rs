//! Outside adapters: the foundry that takes the signed bundle (DESIGN.md §5.3).
//!
//! make_foundry(name) returns an adapter whose submit gives "accepted", "rejected" or "pending" with a report a person can
//! read.
//!
//! - dryrun: checks the manifest; may reject once at random on attempt 1 (sim["fail"]["outside"]).
//! - local-precheck: checks the manifest and runs precheck_gds.py on every GDSII file (.gds, .gds2).
//! - manual: nothing is sent; a person records the foundry's answer later.

use crate::machine::Machine;
use factory_core::py;
use factory_core::pyrandom::Random;
use factory_core::util::sha256_file;
use factory_core::{Error, Result};
use serde_json::{Map, Value};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const LAYOUT_SUFFIXES: [&str; 3] = [".gds", ".gds2", ".oas"];
const GDS_SUFFIXES: [&str; 2] = [".gds", ".gds2"];
const UNLISTED_OK: [&str; 2] = ["manifest.json", "signature.json"];
const PRECHECK_TIMEOUT: Duration = Duration::from_secs(1800);
const PRECHECK_SCRIPT: &str = "assets/tools/precheck_gds.py";
const MANUAL_REPORT: &str = "The bundle is ready to upload. Record the foundry's answer when it arrives.";
const NO_GDS_REPORT: &str = "The bundle has no GDSII file.";
const DEFAULT_P_FAIL: f64 = 0.05;

/// status: "accepted" | "rejected" | "pending"
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FoundryAnswer {
    pub status: String,
    pub report: String,
}

pub trait Foundry: Send + Sync {
    /// 'dryrun' | 'local-precheck' | 'manual'
    fn name(&self) -> &str;
    fn submit(&self, order_id: &str, bundle_dir: &Path, attempt: i64) -> Result<FoundryAnswer>;
}

/// Makes the adapter a setting names, as `make_foundry` with the computer filled in. The task loop's tests put their own here.
pub type FoundryFactory = Arc<dyn Fn(&str, Option<&Value>, i64) -> Result<Box<dyn Foundry>> + Send + Sync>;

/// Problems with the bundle's manifest, in plain words. Empty when every file matches.
pub fn manifest_findings(bundle_dir: &Path) -> Vec<String> {
    let manifest = bundle_dir.join("manifest.json");
    if !manifest.is_file() {
        return vec!["there is no manifest.json in the bundle".into()];
    }
    let listed = match read_manifest(&manifest) {
        Ok(Value::Object(map)) => map,
        Ok(_) => return vec!["manifest.json must map each file to its sha256".into()],
        Err(why) => return vec![format!("manifest.json is not valid JSON ({why})")],
    };
    let mut problems: Vec<String> = Vec::new();
    let mut keys: Vec<(&String, &Value)> = listed.iter().collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    for (rel, expected) in keys {
        if let Some(bad) = unsafe_key(rel) {
            problems.push(bad);
            continue;
        }
        let path = bundle_dir.join(rel);
        if is_symlink(&path) {
            problems.push(format!("{rel} is a symlink, which is not allowed"));
        } else if !path.is_file() {
            problems.push(format!("{rel} is listed in the manifest but missing from the bundle"));
        } else if !checksum_matches(&path, expected) {
            problems.push(format!("{rel} does not match its checksum in the manifest"));
        }
    }
    for path in entries(bundle_dir) {
        if path.is_dir() && !is_symlink(&path) {
            continue;
        }
        let rel = relative_text(bundle_dir, &path);
        if UNLISTED_OK.contains(&rel.as_str()) && !is_symlink(&path) {
            continue;
        }
        if !listed.contains_key(&rel) {
            problems.push(format!("{rel} is in the bundle but not listed in the manifest"));
        }
    }
    problems
}

fn read_manifest(manifest: &Path) -> std::result::Result<Value, String> {
    let text = fs::read_to_string(manifest).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn checksum_matches(path: &Path, expected: &Value) -> bool {
    match (expected.as_str(), sha256_file(path)) {
        (Some(want), Ok(got)) => want == got,
        _ => false,
    }
}

/// A manifest key must be a relative path inside the bundle: no absolute path, no '..'.
fn unsafe_key(rel: &str) -> Option<String> {
    if rel.is_empty() {
        return Some(format!("manifest key {} is not a file name", py::repr_str(rel)));
    }
    let drive = rel.len() >= 2 && rel.as_bytes()[0].is_ascii_alphabetic() && rel.as_bytes()[1] == b':';
    if rel.starts_with(['/', '\\']) || drive {
        return Some(format!("manifest key {rel} is an absolute path"));
    }
    if rel.split(['\\', '/']).any(|part| part == "..") {
        return Some(format!("manifest key {rel} contains '..'"));
    }
    None
}

/// Every entry under the folder, sorted by path. It does not look inside symbolic links.
fn entries(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(read) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(path.clone());
            }
            found.push(path);
        }
    }
    found.sort();
    found
}

/// The path inside the bundle, with '/' between the parts (what the manifest uses).
fn relative_text(bundle: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(bundle).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Python's Path.suffix, lower case: ".gds" for "chip.GDS", "" for a name with no dot after its first character.
fn suffix_of(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_lowercase(),
        _ => String::new(),
    }
}

fn rejected(problems: &[String]) -> FoundryAnswer {
    FoundryAnswer {
        status: "rejected".into(),
        report: format!("The foundry's precheck found problems: {}.", problems.join("; ")),
    }
}

/// Simulated foundry. Rejects some first submissions at random, reproducibly from the seed.
pub struct DryRunFoundry {
    sim: Option<Value>,
    seed: i64,
}

impl DryRunFoundry {
    /// sim["fail"]["outside"], 0.05 when it is not there or not a number.
    fn p_fail(&self) -> f64 {
        let outside = self.sim.as_ref().and_then(|s| s.get("fail")).and_then(|f| f.get("outside"));
        let number = match outside {
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        number.unwrap_or(DEFAULT_P_FAIL)
    }
}

impl Foundry for DryRunFoundry {
    fn name(&self) -> &str {
        "dryrun"
    }

    fn submit(&self, order_id: &str, bundle_dir: &Path, attempt: i64) -> Result<FoundryAnswer> {
        let problems = manifest_findings(bundle_dir);
        if !problems.is_empty() {
            return Ok(rejected(&problems));
        }
        if attempt == 1 {
            let mut rng = Random::from_text(&format!("{}|{}|foundry", self.seed, order_id));
            if rng.random() < self.p_fail() {
                return Ok(FoundryAnswer {
                    status: "rejected".into(),
                    report: "The foundry's precheck found a shape outside the seal ring on the top level. \
                             Fix it and send the files again."
                        .into(),
                });
            }
        }
        Ok(FoundryAnswer {
            status: "accepted".into(),
            report: "The foundry's precheck passed every file.".into(),
        })
    }
}

/// Checks the manifest and runs precheck_gds.py on every GDSII file in the bundle.
pub struct LocalPrecheckFoundry {
    machine: Arc<Machine>,
    timeout: Duration,
}

impl Foundry for LocalPrecheckFoundry {
    fn name(&self) -> &str {
        "local-precheck"
    }

    fn submit(&self, _order_id: &str, bundle_dir: &Path, _attempt: i64) -> Result<FoundryAnswer> {
        let layout: Vec<PathBuf> = entries(bundle_dir)
            .into_iter()
            .filter(|p| p.is_file() && LAYOUT_SUFFIXES.contains(&suffix_of(&file_name(p)).as_str()))
            .collect();
        if layout.is_empty() {
            return Ok(FoundryAnswer {
                status: "rejected".into(),
                report: NO_GDS_REPORT.into(),
            });
        }
        let mut problems = manifest_findings(bundle_dir);
        let mut skipped: Vec<String> = Vec::new();
        for path in &layout {
            let name = file_name(path);
            if !GDS_SUFFIXES.contains(&suffix_of(&name).as_str()) {
                skipped.push(format!("{name}: OASIS files are not checked locally"));
                continue;
            }
            let (problem, notes) = precheck_one(&self.machine, path, self.timeout);
            problems.extend(problem);
            skipped.extend(notes);
        }
        if !problems.is_empty() {
            return Ok(rejected(&problems));
        }
        if !skipped.is_empty() {
            return Ok(FoundryAnswer {
                status: "accepted".into(),
                report: format!(
                    "The local precheck passed, but some checks were skipped: {}.",
                    skipped.join("; ")
                ),
            });
        }
        Ok(FoundryAnswer {
            status: "accepted".into(),
            report: "The local precheck passed every file.".into(),
        })
    }
}

/// Nothing is sent. A person uploads the bundle and records the answer.
pub struct ManualFoundry;

impl Foundry for ManualFoundry {
    fn name(&self) -> &str {
        "manual"
    }

    fn submit(&self, _order_id: &str, _bundle_dir: &Path, _attempt: i64) -> Result<FoundryAnswer> {
        Ok(FoundryAnswer {
            status: "pending".into(),
            report: MANUAL_REPORT.into(),
        })
    }
}

enum RunError {
    TimedOut,
    CouldNotRun(String),
}

/// The OS's words for an error, without the code at the end.
fn os_text(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// Runs a program with the machine's environment and returns its stdout. The program and everything it starts are
/// killed when the time is over.
fn run_capture(machine: &Machine, program: &str, args: &[String], timeout: Duration) -> std::result::Result<String, RunError> {
    let program = machine.which(program).unwrap_or_else(|| program.to_string());
    let mut child = Command::new(&program)
        .args(args)
        .env_clear()
        .envs(&machine.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| RunError::CouldNotRun(os_text(&e)))?;
    let mut stdout = child.stdout.take();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_mut() {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => return Err(RunError::CouldNotRun(os_text(&e))),
        }
        if Instant::now() >= deadline {
            kill_group(child.id());
            let _ = child.wait();
            let _ = reader.join();
            return Err(RunError::TimedOut);
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = reader.join().unwrap_or_default();
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Kills the process group that the child leads (the child was started as its own group).
fn kill_group(pid: u32) {
    // SAFETY: killpg only sends a signal; a group that has already ended is an error that is ignored.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

/// Runs precheck_gds.py on one file. Returns (a problem or None, notes about the checks that were skipped).
fn precheck_one(machine: &Machine, path: &Path, timeout: Duration) -> (Option<String>, Vec<String>) {
    let name = file_name(path);
    let script = machine.root.join(PRECHECK_SCRIPT);
    let args = [
        script.to_string_lossy().into_owned(),
        "--gds".into(),
        path.to_string_lossy().into_owned(),
    ];
    let text = match run_capture(machine, &machine.lab_python(), &args, timeout) {
        Ok(text) => text,
        Err(RunError::TimedOut) => return (Some(format!("{name}: the precheck timed out")), Vec::new()),
        Err(RunError::CouldNotRun(why)) => {
            return (Some(format!("{name}: the precheck could not run ({why})")), Vec::new());
        }
    };
    let result: Map<String, Value> = match serde_json::from_str(&text) {
        Ok(Value::Object(map)) => map,
        _ => return (Some(format!("{name}: the precheck gave no result")), Vec::new()),
    };
    let checks: Vec<&Map<String, Value>> = result
        .get("checks")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    let text_of = |c: &Map<String, Value>, key: &str| py::str_of(c.get(key).unwrap_or(&Value::Null));
    if !result.get("ok").is_some_and(py::truthy) {
        let bad: Vec<String> = checks
            .iter()
            .filter(|c| c.get("ok") == Some(&Value::Bool(false)))
            .map(|c| format!("{}: {}", text_of(c, "check"), text_of(c, "detail")))
            .collect();
        let details = if bad.is_empty() {
            "failed".to_string()
        } else {
            bad.join("; ")
        };
        return (Some(format!("{name}: {details}")), Vec::new());
    }
    let notes = checks
        .iter()
        .filter(|c| c.get("ok").is_none_or(Value::is_null))
        .map(|c| format!("{name}: {} ({})", text_of(c, "check"), text_of(c, "detail")))
        .collect();
    (None, notes)
}

/// Makes the adapter called name, from the blueprint's sim part and the dry run's seed. Error::Invalid for an unknown name.
pub fn make_foundry(name: &str, sim: Option<&Value>, seed: i64, machine: &Arc<Machine>) -> Result<Box<dyn Foundry>> {
    match name {
        "dryrun" => Ok(Box::new(DryRunFoundry { sim: sim.cloned(), seed })),
        "local-precheck" => Ok(Box::new(LocalPrecheckFoundry {
            machine: machine.clone(),
            timeout: PRECHECK_TIMEOUT,
        })),
        "manual" => Ok(Box::new(ManualFoundry)),
        other => Err(Error::invalid(format!("unknown foundry adapter: {other}"))),
    }
}

#[cfg(test)]
#[path = "foundry_tests.rs"]
mod tests;
