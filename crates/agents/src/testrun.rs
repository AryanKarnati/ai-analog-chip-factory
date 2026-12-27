//! Runs a task's tests against one maker approach (DESIGN.md §5.2), checks that a test can fail (§5.5 I) and self-tests
//! a ruler (§5.5 A).

use crate::machine::Machine;
use factory_core::contracts::{CANARY, TestOutcome};
use factory_core::py::{self, Style, loads};
use factory_core::util::{self, Signal, realpath, remove_tree};
use factory_guard::{GB, Guard, Job, Kind};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// File name -> text.
pub type Files = IndexMap<String, String>;
/// ("open" or "hidden", its files)
pub type Part = (String, Files);
/// (a folder, {folder in it: folder it shows read-only}) -> the command prefix that runs a program with only it writable
pub type Jail = Arc<dyn Fn(&Path, &IndexMap<String, PathBuf>) -> Vec<String> + Send + Sync>;

/// Where and how tests run: the same for every call of one task run.
#[derive(Clone)]
pub struct Bench {
    pub machine: Arc<Machine>,
    pub guard: Arc<Guard>,
    /// the task the tests are for (what the dashboard calls the job)
    pub label: String,
    pub python: Option<String>,
    pub hidden_root: Option<PathBuf>,
    /// the hidden items of sealed prompts, by file name
    pub sealed: Files,
    pub jail: Option<Jail>,
    pub timeout_s: f64,
    /// stops a wait for memory
    pub cancel: Option<Arc<Signal>>,
}

const TAIL_LINES: usize = 20;
const HIDDEN_CASE_MAX: usize = 900;
/// Between the cases of the test files that broke in one run: the next maker gets all of them, not only the first.
pub const ALSO: &str = "\nAlso: ";
const HIDDEN_LINE_MIN: usize = 12; // a line of a hidden file this long tells it apart from ordinary words
const HIDDEN_PART: &str = "hidden";
const CHECK_JOBS: usize = 4;
const CHECK_TIMEOUT_S: f64 = 60.0;
const SELFTEST_TIMEOUT_S: f64 = 120.0;
const KILL_GRACE: Duration = Duration::from_secs(10);
const MADE: &str = "made.py";
const WORK: [&str; 3] = ["outputs", "inputs", "tools"];
const RESULT: &str = "result.json";
const FAULT_EXIT: i64 = 97; // the exit code for a mistake of the test itself, not of what was made
const FAULT_MARK: &str = "made.py: ";
/// What a check or a run says when its wait for memory was cancelled: the test did not run, which is no failure of it.
const NOT_RUN: &str = "The test did not run: the lease was lost.";
const CHECK_TEXT_S: f64 = 60.0;
const NOTHING_PASSES: &str = "The test passes with nothing made, so it tests nothing.";
const LAST_LINE: &str = r#"{"pass": true or false, "metrics": {...}, "case": "what broke"}"#;
const MISSING_MODULE: &str = "ModuleNotFoundError: No module named '";

/// Runs every test file of every part on what lies in approach_dir. `verify` looks at the rulers before and after.
/// base_dir holds the factory's own inputs/ and tools/.
pub fn run_tests(bench: &Bench, parts: &[Part], approach_dir: &Path, answer: &Value, base_dir: Option<&Path>,
                 verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
    let keep = Keep::default();
    let Some(job) = bench.guard.start(Kind::Test, &bench.label, bench.cancel.as_deref(), None) else {
        return not_run();
    };
    let base = base_dir.unwrap_or(approach_dir);
    let problems = verify.map(|check| check(&approach_dir.join("tools"))).unwrap_or_default();
    if !problems.is_empty() {
        return TestOutcome { case: Some(format!("A ruler was changed: {}", problems.join("; "))), ..TestOutcome::default() };
    }
    if let Some(link) = link_out(&approach_dir.join("outputs")) {
        return TestOutcome {
            case: Some(format!("{link} is a link that leads out of outputs/. Put the file itself there.")),
            ..TestOutcome::default()
        };
    }
    let round = Round { bench, job: &job, keep: &keep, python: python_of(bench), base_dir: base, answer,
                        timeout_s: bench.timeout_s };
    let outputs = approach_dir.join("outputs");
    let outputs = outputs.as_path();

    let mut metrics = Map::new();
    let mut details = Vec::new();
    let mut cases: Vec<String> = Vec::new();
    let mut fault = None;
    let mut ran = 0;
    let mut all_passed = true;
    for (part_name, files) in parts {
        let names = test_names(files);
        if names.is_empty() {
            continue;
        }
        let hidden = part_name == HIDDEN_PART;
        let results = match run_names(&round, part_name, files, &names, Some(outputs)) {
            Ok(results) => results,
            Err(exc) => return could_not_start(&exc),
        };
        for name in &names {
            ran += 1;
            let Some(res) = results.get(name) else { continue };
            if !hidden {
                metrics.extend(res.metrics.clone());
            }
            if !res.passed {
                all_passed = false;
                if fault.is_none() {
                    if let Some(text) = &res.fault {
                        fault = Some(format!("{name}: {text}"));
                    }
                }
                let case = case_text(name, res, hidden, files, job.limit());
                if !cases.contains(&case) {
                    cases.push(case);
                }
            }
            details.push(json!({
                "name": name, "part": part_name, "passed": res.passed, "exit": res.exit,
                "tail": (if hidden { "(hidden)" } else { res.tail.as_str() }),
            }));
        }
    }

    if ran == 0 {
        return TestOutcome {
            metrics,
            case: Some("No tests ran: no test_*.py files were given.".into()),
            details,
            ..TestOutcome::default()
        };
    }
    let case = (!cases.is_empty()).then(|| cases.join(ALSO));
    TestOutcome { passed: all_passed, metrics, case, fault, details }
}

/// What is wrong with a test, before it is used: it must run, follow the rules and fail when nothing was made.
pub fn check_tests(bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> {
    check_tests_within(bench, parts, base_dir, CHECK_TIMEOUT_S, CHECK_TEXT_S)
}

/// Runs a ruler's --help and --selftest. None when both exit 0, else one plain sentence.
pub fn selftest_ruler(bench: &Bench, path: &Path) -> Option<String> {
    selftest_within(bench, path, SELFTEST_TIMEOUT_S)
}

/// Copies what is in src into dst (made if missing); links stay links.
pub fn copy_folder(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    let done = Command::new("cp").arg("-R").arg("--").arg(format!("{}/.", src.display())).arg(dst).output()?;
    if done.status.success() {
        return Ok(());
    }
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stderr = String::from_utf8_lossy(&done.stderr);
    Err(io::Error::other(format!("{name}/ could not be copied: {}", py::head(py::strip(&stderr), 300))))
}

/// Puts made.py beside the tests in this folder. The factory's own always replaces one that is there.
pub fn put_made(folder: &Path) -> io::Result<()> {
    match fs::remove_file(folder.join(MADE)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::copy(util::assets_dir().join(MADE), folder.join(MADE)).map(|_| ())
}

// ───────────────────────── one run of the tests ─────────────────────────

/// What one test file did. exit is negative when a signal ended it, as Python's return code is.
struct Run {
    passed: bool,
    exit: Option<i64>,
    tail: String,
    metrics: Map<String, Value>,
    json_case: Option<String>,
    timed_out: bool,
    stderr: String,
    fault: Option<String>,
    /// it was stopped for too much memory while the guard's job counted such a stop
    memory_stopped: bool,
    timeout_s: f64,
}

/// What a round of tests shares: the bench, the job, the Python and the folders.
struct Round<'a> {
    bench: &'a Bench,
    job: &'a Job,
    keep: &'a Keep,
    python: String,
    base_dir: &'a Path,
    answer: &'a Value,
    timeout_s: f64,
}

/// Runs the named test files of one part in one fresh folder. Returns {name: run}. Err when the folder cannot be
/// prepared (the text of the error is the reason).
fn run_names(round: &Round, part_name: &str, files: &Files, names: &[String], outputs: Option<&Path>)
    -> Result<IndexMap<String, Run>, String> {
    let bench = round.bench;
    let hidden = part_name == HIDDEN_PART;
    let folders = [("outputs", outputs.map(Path::to_path_buf)),
                   ("inputs", Some(round.base_dir.join("inputs"))),
                   ("tools", Some(round.base_dir.join("tools")))];
    let work: IndexMap<String, PathBuf> = folders.into_iter()
        .filter_map(|(sub, folder)| folder.filter(|f| f.is_dir()).map(|f| (sub.to_string(), f)))
        .collect();
    let root = make_folder(part_name, bench.hidden_root.as_deref(), round.keep)?;
    let root = root.as_path();
    let jailed = bench.jail.is_some();
    prepare(root, &work, round.answer, files, hidden, &bench.sealed, jailed)?;
    let env = env_for(&bench.machine, root, hidden, jailed);
    let prefix = bench.jail.as_ref().map(|jail| jail.as_ref()(root, &work)).unwrap_or_default();
    let mut results = IndexMap::new();
    for name in names {
        let run = run_one(round.job, name, root, &env, round.timeout_s, &round.python, &prefix)
            .map_err(|e| e.to_string())?;
        results.insert(name.clone(), run);
    }
    Ok(results)
}

/// A folder of a test or a ruler. Dropped, it is removed as far as that goes: a folder that a maker locked is opened
/// first, and a link is removed, never followed (util::remove_tree).
pub(crate) struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        remove_tree(&self.0);
    }
}

/// The folders of one call. It is declared before the call's job, so the job (which stops every program it started)
/// is dropped before any folder is removed.
type Keep = Mutex<Vec<Scratch>>;

/// A fresh folder for one part (mode 0700), removed with the call (see Scratch). It goes under hidden_root when given.
fn make_folder(part_name: &str, hidden_root: Option<&Path>, keep: &Keep) -> Result<PathBuf, String> {
    let prefix = format!("factory-{part_name}-");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).permissions(fs::Permissions::from_mode(0o700));
    let made = match hidden_root {
        Some(dir) => fs::create_dir_all(dir).and_then(|()| builder.tempdir_in(dir)),
        None => builder.tempdir(),
    };
    let path = made.map_err(|e| e.to_string())?.keep();
    keep.lock().push(Scratch(path.clone()));
    Ok(path)
}

/// Fills a test's folder. work: the folders outputs, inputs and tools that exist. jailed: the sandbox shows them.
fn prepare(root: &Path, work: &IndexMap<String, PathBuf>, answer: &Value, files: &Files, hidden: bool, sealed: &Files,
           jailed: bool) -> Result<(), String> {
    write_part(root, files)?;
    for sub in WORK {
        let folder = root.join(sub);
        match work.get(sub) {
            Some(src) if !jailed && sub == "outputs" => copy_folder(src, &folder).map_err(|e| e.to_string())?,
            Some(src) if !jailed => symlink(realpath(src), &folder).map_err(|e| e.to_string())?,
            _ => fs::create_dir_all(&folder).map_err(|e| e.to_string())?,
        }
    }
    let style = Style { indent: Some(1), ..Style::default() };
    fs::write(root.join(RESULT), py::dumps_with(answer, style)).map_err(|e| e.to_string())?;
    put_made(root).map_err(|e| e.to_string())?;
    if hidden {
        let sealed_root = root.join("sealed");
        fs::create_dir_all(&sealed_root).map_err(|e| e.to_string())?;
        write_part(&sealed_root, sealed)?;
    }
    Ok(())
}

/// Writes a part's files into root. A name that leads out of root is refused.
fn write_part(root: &Path, files: &Files) -> Result<(), String> {
    for (name, text) in files {
        let target = inside(root, name)
            .ok_or_else(|| format!("test file name escapes its folder: {}", py::repr_str(name)))?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&target, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The real path of a name inside root, or None when it is root itself or leads out of it.
fn inside(root: &Path, name: &str) -> Option<PathBuf> {
    let real_root = realpath(root);
    let target = realpath(&root.join(name));
    (target != real_root && target.starts_with(&real_root)).then_some(target)
}

/// The environment of a test: the machine's, with the folders, the result and the sealed folder of this run.
fn env_for(machine: &Machine, root: &Path, hidden: bool, jailed: bool) -> BTreeMap<String, String> {
    let mut env = machine.test_env();
    for sub in WORK {
        env.insert(format!("FACTORY_{}", sub.to_uppercase()), root.join(sub).display().to_string());
    }
    env.insert("FACTORY_RESULT".into(), root.join(RESULT).display().to_string());
    env.insert("PYTHONDONTWRITEBYTECODE".into(), "1".into());
    if hidden {
        env.insert("FACTORY_SEALED".into(), root.join("sealed").display().to_string());
    }
    if jailed {
        // what agents made runs in a second, narrower sandbox
        let shown: Vec<String> = WORK.iter().map(|s| s.to_string()).chain([RESULT.into(), MADE.into()]).collect();
        let argv = machine.inner_jail(root, &shown);
        env.insert("FACTORY_JAIL".into(), py::dumps(&Value::from(argv)));
    }
    env
}

/// Runs one test file in the test's folder, in its own process group. The job counts a program it stopped for memory.
fn run_one(job: &Job, name: &str, root: &Path, env: &BTreeMap<String, String>, timeout_s: f64, python: &str,
           prefix: &[String]) -> io::Result<Run> {
    let mut argv = prefix.to_vec();
    argv.extend([python.to_string(), MADE.to_string(), name.to_string()]);
    let kills = job.memory_kills();
    let got = capture(job, &argv, root, env, secs(timeout_s), None)?;
    let memory_stopped = job.memory_kills() > kills && matches!(got.exit, Some(-9) | Some(137));
    // Makers read the case. The path of this folder leads to the checker's, which they may not even name (§5.4).
    let stdout = strip_folder(&got.stdout, root);
    let stderr = strip_folder(&got.stderr, root);
    let mut run = Run {
        passed: false, exit: got.exit, tail: String::new(), metrics: Map::new(), json_case: None,
        timed_out: got.timed_out, stderr: stderr.clone(), fault: None, memory_stopped, timeout_s,
    };
    if got.timed_out {
        run.tail = tail_of(&format!("{stdout}{stderr}"));
        if !memory_stopped {
            run.fault = Some(late_text(timeout_s));
        }
        return Ok(run);
    }
    let obj = last_json_object(&stdout).unwrap_or_default();
    run.metrics = obj.get("metrics").and_then(Value::as_object).cloned().unwrap_or_default();
    let joined = if stderr.is_empty() { stdout.clone() } else { format!("{stdout}\n{stderr}") };
    run.tail = tail_of(&joined);
    run.json_case = obj.get("case").and_then(Value::as_str).map(py::strip).filter(|c| !c.is_empty()).map(str::to_string);
    run.passed = got.exit == Some(0) && obj.get("pass") == Some(&Value::Bool(true));
    run.fault = fault_text(got.exit, obj.get("pass"), &stderr);
    Ok(run)
}

/// A file that the clock stopped says nothing about what was made (F35): a unit that met its limits lost a try because
/// its hidden test gave one simulation as much time as the whole file has.
fn late_text(limit_s: f64) -> String {
    format!("It was stopped after {} s with what the maker handed over, before it came to a verdict. Either it takes too \
             long with a real result, or a program in it has a timeout that leaves the file no time to say so. Test fewer \
             cases or a part of the result, and give every program a timeout that lets the file end with its last line.",
            py::fmt_g(limit_s))
}

/// What the test itself did wrong, whatever was made: it broke a rule of made.py, or its verdict cannot be read.
fn fault_text(exit: Option<i64>, said: Option<&Value>, stderr: &str) -> Option<String> {
    if exit == Some(FAULT_EXIT) {
        let marked = split_lines(stderr).into_iter().filter_map(|line| line.strip_prefix(FAULT_MARK)).next_back();
        return Some(marked.unwrap_or("It broke a rule of made.py.").to_string());
    }
    if exit == Some(0) && !matches!(said, Some(Value::Bool(_))) {
        return Some(format!("It ended without its last line {LAST_LINE}."));
    }
    match exit {
        Some(code) if code != 0 && said == Some(&Value::Bool(true)) => {
            Some(format!("It said \"pass\": true and then ended with exit code {code}."))
        }
        _ => None,
    }
}

/// The case for a failing file. A hidden file never contributes its output: only its JSON case, when that gives
/// nothing away, or a fixed sentence. A file that made.py did not report, but that the memory guard stopped, says so.
fn case_text(name: &str, res: &Run, hidden: bool, files: &Files, limit: u64) -> String {
    if hidden {
        if let Some(case) = &res.json_case {
            if !gives_away(case, files) {
                return py::head(&format!("Hidden test: {case}"), HIDDEN_CASE_MAX).to_string();
            }
        }
        if res.memory_stopped {
            return format!("Hidden test: {}", memory_text(name, limit));
        }
        if res.timed_out {
            return format!("Hidden test: {name} timed out after {} s.", py::fmt_g(res.timeout_s));
        }
        return format!("Hidden test: {name} failed.");
    }
    if let Some(case) = &res.json_case {
        return case.clone();
    }
    if res.memory_stopped {
        return memory_text(name, limit);
    }
    if res.timed_out {
        return format!("timed out after {} s", py::fmt_g(res.timeout_s));
    }
    if !res.tail.is_empty() {
        return res.tail.clone();
    }
    format!("{name} failed with exit code {}", exit_text(res.exit))
}

/// The case of a test that the memory guard stopped: its name and the limit of its job, to one decimal.
fn memory_text(name: &str, limit: u64) -> String {
    format!("{name}: the test used more memory than it may ({:.1} GB) and was stopped.", limit as f64 / GB as f64)
}

/// Whether a text holds a line of a hidden file, or the canary. (The task loop looks for sealed items.)
fn gives_away(text: &str, files: &Files) -> bool {
    text.contains(CANARY)
        || files.values().flat_map(|body| split_lines(body)).map(str::trim)
            .any(|line| line.chars().count() >= HIDDEN_LINE_MIN && text.contains(line))
}

// ───────────────────────── starting a command ─────────────────────────

/// What a command printed and how it ended.
struct Captured {
    exit: Option<i64>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Runs argv in its own process group, inside the job. `input` goes to its stdin, when given (else it inherits stdin).
/// When it does not finish in time, the whole group is killed.
fn capture(job: &Job, argv: &[String], cwd: &Path, env: &BTreeMap<String, String>, timeout: Duration,
           input: Option<&str>) -> io::Result<Captured> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::Error::other("there is no program to run"));
    };
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd).env_clear().envs(env).process_group(0)
        .stdout(Stdio::piped()).stderr(Stdio::piped())
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::inherit() });
    job.enter(&mut command);
    let mut child = command.spawn()?;
    let pid = child.id();
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        let text = text.to_string();
        // not waited for: a program that ends early leaves nothing to write to
        thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
    let out = text_of(child.stdout.take());
    let err = text_of(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut stdout = out.recv_timeout(left(deadline)).ok();
    let mut stderr = err.recv_timeout(left(deadline)).ok();
    if stdout.is_some() && stderr.is_some() {
        if let Some(status) = wait_until(&mut child, deadline)? {
            kill_group(pid);
            return Ok(Captured {
                exit: exit_code(&status),
                stdout: stdout.take().unwrap_or_default(),
                stderr: stderr.take().unwrap_or_default(),
                timed_out: false,
            });
        }
    }
    // too long: stop it and everything it started, and keep what it printed until now. One grace in all for the
    // pipes: a program that started its own session may still hold them.
    kill_group(pid);
    // SIGKILL cannot be caught, so the child is gone once it is reaped
    let _ = child.kill();
    let _ = child.wait();
    let grace = Instant::now() + KILL_GRACE;
    let stdout = stdout.or_else(|| out.recv_timeout(left(grace)).ok()).unwrap_or_default();
    let stderr = stderr.or_else(|| err.recv_timeout(left(grace)).ok()).unwrap_or_default();
    Ok(Captured { exit: None, stdout, stderr, timed_out: true })
}

/// Reads a pipe to its end on a thread of its own; the text comes through the channel.
fn text_of<R: Read + Send + 'static>(pipe: Option<R>) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    rx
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

/// Kills the process group, so grandchildren (sleep, ngspice, ...) die with it. Nothing to do when it is gone.
fn kill_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: killpg only sends a signal; a group that is gone gives ESRCH, which is ignored
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

fn exit_code(status: &ExitStatus) -> Option<i64> {
    status.code().map(i64::from).or_else(|| status.signal().map(|s| -i64::from(s)))
}

fn exit_text(exit: Option<i64>) -> String {
    exit.map_or_else(|| "None".to_string(), |code| code.to_string())
}

fn left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// A time in seconds as a Duration (a setting that is not a number waits for nothing).
fn secs(seconds: f64) -> Duration {
    Duration::from_secs_f64(if seconds.is_finite() { seconds.clamp(0.0, 1e9) } else { 0.0 })
}

fn python_of(bench: &Bench) -> String {
    bench.python.clone().unwrap_or_else(|| bench.machine.lab_python())
}

/// The sorted names of a part's test files.
fn test_names(files: &Files) -> Vec<String> {
    let mut names: Vec<String> = files.keys().filter(|name| is_test_name(name)).cloned().collect();
    names.sort();
    names
}

fn is_test_name(name: &str) -> bool {
    let base = Path::new(name).file_name().and_then(|f| f.to_str()).unwrap_or("");
    base.starts_with("test_") && base.ends_with(".py")
}

/// Strips the folder of a run from a text the test printed. A maker reads it, so the path must not show.
fn strip_folder(text: &str, root: &Path) -> String {
    let mut folders = vec![root.display().to_string()];
    let real = realpath(root).display().to_string();
    if !folders.contains(&real) {
        folders.push(real);
    }
    folders.iter().fold(text.to_string(), |text, folder| text.replace(&format!("{folder}/"), ""))
}

/// The last non-empty line of stdout, when it is a JSON object.
fn last_json_object(stdout: &str) -> Option<Map<String, Value>> {
    let line = split_lines(stdout).into_iter().rev().find(|line| !py::strip(line).is_empty())?;
    match loads(line) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// The last 20 lines of a text, without the whitespace at its end.
fn tail_of(output: &str) -> String {
    let lines = split_lines(output);
    let start = lines.len().saturating_sub(TAIL_LINES);
    py::strip_end(&lines[start..].join("\n")).to_string()
}

/// Python's str.splitlines: the line breaks of Python (not only \n).
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            continue;
        }
        lines.push(&text[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && text.as_bytes().get(start) == Some(&b'\n') {
            chars.next();
            start += 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The outcome of a test whose wait for memory was cancelled: it did not run, so it is not a failure of the test.
fn not_run() -> TestOutcome {
    TestOutcome { case: Some(NOT_RUN.into()), fault: Some(NOT_RUN.into()), ..TestOutcome::default() }
}

/// The outcome for a test that did not start.
fn could_not_start(reason: &str) -> TestOutcome {
    TestOutcome { case: Some(format!("The test could not start: {}", py::one_line(reason, 200))), ..TestOutcome::default() }
}

/// The first link in outputs/ that leads out of it: it could show a sealed file, and nothing is posted by it. Returns
/// its name as "outputs/<path>".
fn link_out(outputs: &Path) -> Option<String> {
    let base = realpath(outputs);
    find_link_out(&base, &base).map(|path| format!("outputs/{}", path.strip_prefix(&base).unwrap_or(&path).display()))
}

fn find_link_out(base: &Path, dir: &Path) -> Option<PathBuf> {
    let entries: Vec<fs::DirEntry> = fs::read_dir(dir).ok()?.flatten().collect();
    for entry in &entries {
        let path = entry.path();
        let is_link = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        if is_link && !realpath(&path).starts_with(base) {
            return Some(path);
        }
    }
    for entry in &entries {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if let Some(found) = find_link_out(base, &entry.path()) {
                return Some(found);
            }
        }
    }
    None
}

// ───────────────────────── checking the tests (§5.5 I) ─────────────────────────

/// What check_text.py says about one file of a part.
#[derive(Deserialize)]
struct Checked {
    problems: Vec<String>,
    syntax_error: Option<String>,
    line: Option<i64>,
    imports: Vec<String>,
}

/// A test file that is to run in a check, with what check_text.py found in it.
struct Pending<'a> {
    part: &'a str,
    name: String,
    files: &'a Files,
    imports: Vec<String>,
}

fn check_tests_within(bench: &Bench, parts: &[Part], base_dir: &Path, timeout_s: f64, text_s: f64) -> Vec<String> {
    let keep = Keep::default();
    let Some(job) = bench.guard.start(Kind::Test, &bench.label, bench.cancel.as_deref(), None) else {
        return vec![NOT_RUN.into()];
    };
    let python = python_of(bench);
    let checked = match check_texts(&job, bench, &python, parts, text_s) {
        Ok(checked) => checked,
        Err(exc) => return vec![format!("The test files could not be checked: {exc}.")],
    };
    let mut checked = checked.into_iter();
    let mut problems = Vec::new();
    let mut pending: Vec<Pending> = Vec::new();
    for (part_name, files) in parts {
        for name in py_names(files) {
            let Some(item) = checked.next() else {
                return vec![format!("The test files could not be checked: no answer for {name}.")];
            };
            if let Some(msg) = item.syntax_error {
                let line = item.line.map_or_else(|| "?".to_string(), |n| n.to_string());
                problems.push(format!("{name} has a syntax error on line {line}: {msg}."));
                continue;
            }
            problems.extend(item.problems);
            if is_test_name(&name) {
                pending.push(Pending { part: part_name, name, files, imports: item.imports });
            }
        }
    }
    if pending.is_empty() && problems.is_empty() {
        return vec!["No test_*.py file was written, so nothing is tested.".into()];
    }

    let read_wrong = problems.len();
    let empty = empty_answer();
    let round = Round { bench, job: &job, keep: &keep, python, base_dir, answer: &empty, timeout_s };
    let outcomes = run_pending(&round, &pending);
    let mut all_passed = problems.is_empty();
    for (item, outcome) in pending.iter().zip(&outcomes) {
        let name = &item.name;
        let res = match outcome {
            Ok(res) => res,
            Err(exc) => {
                all_passed = false;
                problems.push(format!("{name} could not start: {}.", py::one_line(exc, 200)));
                continue;
            }
        };
        if res.timed_out {
            all_passed = false;
            problems.push(format!("{name} did not finish in {} s with nothing made.", py::fmt_g(timeout_s)));
            continue;
        }
        if res.passed {
            continue;
        }
        all_passed = false;
        if res.memory_stopped {
            // a test that needs more memory than its job may has not shown that it can fail
            problems.push(memory_text(name, job.limit()));
            continue;
        }
        if let Some(text) = &res.fault {
            // not the same mistake twice
            if !problems[..read_wrong].iter().any(|p| p.starts_with(&format!("{name} "))) {
                problems.push(format!("{name}: {text}"));
            }
            continue;
        }
        for module in missing_modules(&res.stderr) {
            let top = module.split('.').next().unwrap_or(module);
            if item.imports.iter().any(|imported| imported == top) {
                problems.push(format!("{name} needs {top}, which is not installed for this Python. If it is something the \
                                       maker makes, use made.call."));
                break;
            }
        }
    }
    if all_passed && !outcomes.is_empty() {
        problems.push(NOTHING_PASSES.into());
    }
    problems
}

/// Runs each pending test on an empty answer, up to CHECK_JOBS at once. The results keep the order of the list.
fn run_pending(round: &Round, pending: &[Pending]) -> Vec<Result<Run, String>> {
    let slots: Vec<Mutex<Option<Result<Run, String>>>> = pending.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..CHECK_JOBS.min(pending.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let (Some(item), Some(slot)) = (pending.get(i), slots.get(i)) else { break };
                    let names = std::slice::from_ref(&item.name);
                    let outcome = run_names(round, item.part, item.files, names, None)
                        .and_then(|mut runs| runs.swap_remove(&item.name).ok_or_else(|| "it did not run".to_string()));
                    *slot.lock() = Some(outcome);
                }
            });
        }
    });
    slots.into_iter().map(|slot| slot.into_inner().unwrap_or_else(|| Err("it did not run".to_string()))).collect()
}

/// The texts of every .py file of every part, read by check_text.py in one run (its parts, its files, its names). It
/// runs with -I and in a time limit. When it fails, the reason is its last line on stderr.
fn check_texts(job: &Job, bench: &Bench, python: &str, parts: &[Part], limit_s: f64) -> Result<Vec<Checked>, String> {
    let listed: Vec<Value> = parts.iter().map(|(_, files)| {
        let texts: Map<String, Value> = files.iter().map(|(n, t)| (n.clone(), Value::String(t.clone()))).collect();
        json!({ "files": texts })
    }).collect();
    let request = py::dumps(&json!({ "parts": listed }));
    let dir = util::assets_dir();
    let argv = [python.to_string(), "-I".to_string(), dir.join("check_text.py").display().to_string()];
    let got = capture(job, &argv, &dir, &bench.machine.test_env(), secs(limit_s), Some(&request))
        .map_err(|e| e.to_string())?;
    if got.timed_out {
        return Err(format!("it did not finish in {} s", py::fmt_g(limit_s)));
    }
    if got.exit != Some(0) {
        let last = split_lines(&got.stderr).into_iter().map(py::strip).rfind(|l| !l.is_empty());
        return Err(last.map_or_else(|| format!("it ended with exit code {}", exit_text(got.exit)), str::to_string));
    }
    serde_json::from_str(&got.stdout).map_err(|e| e.to_string())
}

/// The names of a part's .py files, sorted: the order check_text.py answers in.
fn py_names(files: &Files) -> Vec<String> {
    let mut names: Vec<String> = files.keys().filter(|name| name.ends_with(".py")).cloned().collect();
    names.sort();
    names
}

/// The module names of the "No module named" lines of a stderr.
fn missing_modules(stderr: &str) -> Vec<&str> {
    stderr.match_indices(MISSING_MODULE)
        .filter_map(|(i, mark)| {
            let rest = &stderr[i + mark.len()..];
            rest.find('\'').filter(|end| *end > 0).map(|end| &rest[..end])
        })
        .collect()
}

/// The answer that a check runs with: every part empty (made.py's EMPTY_ANSWER).
fn empty_answer() -> Value {
    json!({
        "summary": "", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [],
        "journal": [], "seal": [], "decision_needed": null,
    })
}

// ───────────────────────── a ruler's self-test (§5.5 A) ─────────────────────────

fn selftest_within(bench: &Bench, path: &Path, timeout_s: f64) -> Option<String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let keep = Keep::default();
    let Some(job) = bench.guard.start(Kind::Test, &bench.label, bench.cancel.as_deref(), None) else {
        return Some(NOT_RUN.into());
    };
    let tmp_path = match make_folder("ruler", None, &keep) {
        Ok(folder) => folder,
        Err(exc) => return Some(format!("{name} could not be checked: {exc}.")),
    };
    let tmp = tmp_path.as_path();
    // the jail hides the folder the checker wrote it in
    if let Err(exc) = fs::copy(&path, tmp.join(&name)) {
        return Some(format!("{name} could not be checked: {exc}."));
    }
    let prefix = bench.jail.as_ref().map(|jail| jail.as_ref()(tmp, &IndexMap::new())).unwrap_or_default();
    let env = bench.machine.test_env();
    let python = python_of(bench);
    for flag in ["--help", "--selftest"] {
        let mut argv = prefix.clone();
        argv.extend([python.clone(), name.clone(), flag.to_string()]);
        let got = match capture(&job, &argv, tmp, &env, secs(timeout_s), None) {
            Ok(got) => got,
            Err(exc) => return Some(format!("{name} {flag} could not start: {exc}.")),
        };
        if got.timed_out {
            return Some(format!("{name} {flag} did not finish in {} s.", py::fmt_g(timeout_s)));
        }
        if got.exit != Some(0) {
            let text = format!("{}\n{}", got.stdout, got.stderr);
            let last = split_lines(&text).into_iter().map(py::strip).rfind(|l| !l.is_empty())
                .map_or_else(|| "no output".to_string(), str::to_string);
            return Some(format!("{name} {flag} failed with exit code {}: {last}", exit_text(got.exit)));
        }
    }
    None
}

#[cfg(test)]
#[path = "testrun_tests.rs"]
mod tests;
