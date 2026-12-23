//! Outside adapters: the foundry that takes the signed bundle (DESIGN.md §5.3).
//!
//! make_foundry(name) returns an adapter whose submit gives "accepted", "rejected" or "pending" with a report a person can
//! read.
//!
//! - dryrun: checks the manifest; may reject once at random on attempt 1 (sim["fail"]["outside"]).
//! - local-precheck: checks the manifest and runs precheck_gds.py on every GDSII file (.gds, .gds2). The program runs as a
//!   job of the memory guard, and a file that needs more memory than one program may use is an error, not a rejection.
//! - manual: nothing is sent; a person records the foundry's answer later.

use crate::machine::Machine;
use factory_core::py;
use factory_core::pyrandom::Random;
use factory_core::util::sha256_file;
use factory_core::{Error, Result};
use factory_guard::{GB, Guard, Job, Kind};
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Read};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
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

/// Makes the adapter for one name. Tests hand in their own.
pub type FoundryFactory = Arc<dyn Fn(&str, Option<&Value>, i64) -> Result<Box<dyn Foundry>> + Send + Sync>;

/// Problems with the bundle's manifest, in plain words. Empty when every file matches. Error when a file exists but
/// cannot be read.
pub fn manifest_findings(bundle_dir: &Path) -> Result<Vec<String>> {
    let manifest = bundle_dir.join("manifest.json");
    if !manifest.is_file() {
        return Ok(vec!["there is no manifest.json in the bundle".into()]);
    }
    let listed = match read_manifest(&manifest)? {
        Ok(Value::Object(map)) => map,
        Ok(_) => return Ok(vec!["manifest.json must map each file to its sha256".into()]),
        Err(why) => return Ok(vec![format!("manifest.json is not valid JSON ({why})")]),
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
        } else if !checksum_matches(&path, expected)? {
            problems.push(format!("{rel} does not match its checksum in the manifest"));
        }
    }
    for path in entries(bundle_dir)? {
        if path.is_dir() && !is_symlink(&path) {
            continue;
        }
        let (rel, utf8) = relative_text(bundle_dir, &path);
        if utf8 && UNLISTED_OK.contains(&rel.as_str()) && !is_symlink(&path) {
            continue;
        }
        // a name that is not UTF-8 can never be in the manifest
        if !utf8 || !listed.contains_key(&rel) {
            problems.push(format!("{rel} is in the bundle but not listed in the manifest"));
        }
    }
    Ok(problems)
}

/// The OS's words for an error, without the code at the end.
fn os_text(e: &io::Error) -> String {
    let text = e.to_string();
    match text.find(" (os error") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// The bytes of a file. An error when it exists and cannot be read.
fn read_file(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| Error::other(format!("{} could not be read ({})", file_name(path), os_text(&e))))
}

/// The manifest as JSON: Ok with the value, or Err with the reason it is not JSON. Error when it cannot be read.
fn read_manifest(manifest: &Path) -> Result<std::result::Result<Value, String>> {
    let bytes = read_file(manifest)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(Err("the text is not UTF-8".into()));
    };
    Ok(py::loads(&text).map_err(|e| e.to_string()))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Python's check: the recorded checksum must equal the file's lowercase hex digest. An unlisted or non-text checksum
/// never matches.
fn checksum_matches(path: &Path, expected: &Value) -> Result<bool> {
    let Some(want) = expected.as_str() else {
        return Ok(false);
    };
    let got = sha256_file(path).map_err(|e| Error::other(format!("{} could not be read ({})", file_name(path), os_text(&e))))?;
    Ok(want == got)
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

/// Every entry under the folder, sorted by path. It does not look inside symbolic links. Error when a folder cannot be
/// read.
fn entries(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let read = fs::read_dir(&folder)
            .map_err(|e| Error::other(format!("{} could not be read ({})", file_name(&folder), os_text(&e))))?;
        for entry in read {
            let entry = entry.map_err(|e| Error::other(format!("a file could not be read ({})", os_text(&e))))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| Error::other(format!("{} could not be read ({})", file_name(&path), os_text(&e))))?;
            if file_type.is_dir() {
                folders.push(path.clone());
            }
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// The path inside the bundle, with '/' between the parts (what the manifest uses), and whether every part is UTF-8.
/// A part that is not UTF-8 shows its lossy text.
fn relative_text(bundle: &Path, path: &Path) -> (String, bool) {
    let rel = path.strip_prefix(bundle).unwrap_or(path);
    let mut utf8 = true;
    let parts: Vec<String> = rel
        .components()
        .map(|c| {
            let part = c.as_os_str();
            utf8 &= part.to_str().is_some();
            part.to_string_lossy().into_owned()
        })
        .collect();
    (parts.join("/"), utf8)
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
        let problems = manifest_findings(bundle_dir)?;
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

/// Checks the manifest and runs precheck_gds.py on every GDSII file in the bundle, each as a job of the memory guard.
pub struct LocalPrecheckFoundry {
    machine: Arc<Machine>,
    guard: Arc<Guard>,
    timeout: Duration,
}

impl Foundry for LocalPrecheckFoundry {
    fn name(&self) -> &str {
        "local-precheck"
    }

    fn submit(&self, _order_id: &str, bundle_dir: &Path, _attempt: i64) -> Result<FoundryAnswer> {
        let layout: Vec<PathBuf> = entries(bundle_dir)?
            .into_iter()
            .filter(|p| p.is_file() && LAYOUT_SUFFIXES.contains(&suffix_of(&file_name(p)).as_str()))
            .collect();
        if layout.is_empty() {
            return Ok(FoundryAnswer {
                status: "rejected".into(),
                report: NO_GDS_REPORT.into(),
            });
        }
        let mut problems = manifest_findings(bundle_dir)?;
        let mut skipped: Vec<String> = Vec::new();
        for path in &layout {
            let name = file_name(path);
            if !GDS_SUFFIXES.contains(&suffix_of(&name).as_str()) {
                skipped.push(format!("{name}: OASIS files are not checked locally"));
                continue;
            }
            let (problem, notes) = self.precheck_one(path)?;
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

impl LocalPrecheckFoundry {
    /// Runs precheck_gds.py on one file, as a job of the guard. Returns (a problem or None, notes about the checks that
    /// were skipped). Error when the guard stopped the program for using too much memory.
    fn precheck_one(&self, path: &Path) -> Result<(Option<String>, Vec<String>)> {
        let name = file_name(path);
        let Some(job) = self.guard.start(Kind::Test, "precheck", None, None) else {
            return Err(Error::other(format!("{name}: the precheck could not start")));
        };
        let script = self.machine.root.join(PRECHECK_SCRIPT);
        let args = [
            script.to_string_lossy().into_owned(),
            "--gds".into(),
            path.to_string_lossy().into_owned(),
        ];
        let kills = job.memory_kills();
        let got = match capture(&job, &self.machine, &self.machine.lab_python(), &args, self.timeout) {
            Ok(got) => got,
            Err(e) => {
                return Ok((
                    Some(format!("{name}: the precheck could not run ({})", os_text(&e))),
                    Vec::new(),
                ));
            }
        };
        if job.memory_kills() > kills && matches!(got.exit, Some(-9) | Some(137)) {
            return Err(Error::other(format!(
                "{name}: the precheck needed more memory than one program may use here ({:.1} GB).",
                job.limit() as f64 / GB as f64
            )));
        }
        if got.timed_out {
            return Ok((Some(format!("{name}: the precheck timed out")), Vec::new()));
        }
        Ok(read_result(&name, &got.stdout))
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

/// What a finished precheck program left: its exit code, what it printed, and whether the time limit stopped it.
struct Captured {
    exit: Option<i64>,
    stdout: Vec<u8>,
    timed_out: bool,
}

/// Runs a program as a job of the guard, in its own process group, with the machine's environment. The output and the
/// exit must both come by the deadline. Otherwise the group is killed and the answer is a time limit: the output of a
/// grandchild that holds the pipe is not waited for.
fn capture(job: &Job, machine: &Machine, program: &str, args: &[String], timeout: Duration) -> io::Result<Captured> {
    let program = machine.which(program).unwrap_or_else(|| program.to_string());
    let mut command = Command::new(&program);
    command
        .args(args)
        .env_clear()
        .envs(&machine.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    job.enter(&mut command);
    let mut child = command.spawn()?;
    let pid = child.id();
    let out = bytes_of(child.stdout.take());
    let deadline = Instant::now() + timeout;
    if let Ok(stdout) = out.recv_timeout(left(deadline)) {
        if let Some(status) = wait_until(&mut child, deadline)? {
            return Ok(Captured {
                exit: exit_code(&status),
                stdout,
                timed_out: false,
            });
        }
    }
    kill_group(pid);
    let _ = child.kill();
    let _ = child.wait();
    Ok(Captured {
        exit: None,
        stdout: Vec::new(),
        timed_out: true,
    })
}

/// Reads a pipe to its end on a thread of its own; the bytes come through the channel.
fn bytes_of<R: Read + Send + 'static>(pipe: Option<R>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(bytes);
    });
    rx
}

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Waits for the child until the deadline. None when it is still running then.
fn wait_until(child: &mut std::process::Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// The exit code, or minus the signal that ended the program.
fn exit_code(status: &ExitStatus) -> Option<i64> {
    status
        .code()
        .map(i64::from)
        .or_else(|| status.signal().map(|s| -i64::from(s)))
}

/// Kills the process group, so the programs the precheck started die with it. Nothing to do when it is gone.
fn kill_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: killpg only sends a signal; a group that is gone gives ESRCH, which is ignored
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

/// What precheck_gds.py printed, as the file's problem and the notes about its skipped checks.
fn read_result(name: &str, out: &[u8]) -> (Option<String>, Vec<String>) {
    let no_result = || (Some(format!("{name}: the precheck gave no result")), Vec::new());
    let Ok(text) = std::str::from_utf8(out) else {
        return no_result();
    };
    let Ok(Value::Object(result)) = py::loads(text) else {
        return no_result();
    };
    let checks: Vec<&Map<String, Value>> = match result.get("checks") {
        None => Vec::new(),
        Some(v) if !py::truthy(v) => Vec::new(),
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_object).collect(),
        // Python iterates a text or an object and finds no check in it
        Some(Value::String(_)) | Some(Value::Object(_)) => Vec::new(),
        Some(_) => return no_result(),
    };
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

/// Makes the adapter called name, from the blueprint's sim part and the dry run's seed. The local precheck runs its
/// programs as jobs of `guard`. Error::Invalid for an unknown name.
pub fn make_foundry(
    name: &str,
    sim: Option<&Value>,
    seed: i64,
    machine: &Arc<Machine>,
    guard: &Arc<Guard>,
) -> Result<Box<dyn Foundry>> {
    match name {
        "dryrun" => Ok(Box::new(DryRunFoundry { sim: sim.cloned(), seed })),
        "local-precheck" => Ok(Box::new(LocalPrecheckFoundry {
            machine: machine.clone(),
            guard: guard.clone(),
            timeout: PRECHECK_TIMEOUT,
        })),
        "manual" => Ok(Box::new(ManualFoundry)),
        other => Err(Error::invalid(format!("unknown foundry adapter: {other}"))),
    }
}

#[cfg(test)]
#[path = "foundry_tests.rs"]
mod tests;
