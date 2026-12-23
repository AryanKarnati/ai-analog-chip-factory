//! Claude Code, through its command line (claude -p).
//!
//! The prompt goes on stdin, the working folder is the cwd, and every stream-json line is kept in
//! <workdir>/transcript.jsonl. A watchdog kills the whole process group when the time limit passes or when the
//! call's cancel signal is set (the lease was lost). The group is killed whenever the call ends, even if the main
//! process has already exited, because a grandchild may still hold stdout open.
//!
//! Least privilege (DESIGN §5.5 K): every call runs with --permission-mode dontAsk and a private --settings file.
//! Its allow rules name only the tools the role needs; its deny rules keep the agent out of the call's denied paths
//! and the person's secret paths. With the sandbox (bwrap and socat) reading is an allow-list: the agent's own folder,
//! the system's programs, and for its shell the call's read_paths. Anything not allowed is refused without asking.
//!
//! A service that cannot work (usage limit, login, outage, no network) is not a failed try: the result comes back
//! with unavailable set (DESIGN §5.5 E). The job's memory is kept inside its limit by the guard (DESIGN-RUST.md §3).

use crate::backends::away::away_reason;
use crate::backends::thread_vars;
use crate::machine::Machine;
use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, SANDBOX_MODES, Settings};
use factory_core::py;
use factory_core::util::{Signal, token_hex};
use factory_guard::{GB, Guard, Job, Kind};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{env, iter};

const TOOLS_WRITE: &str = "Bash,Read,Write,Edit,Glob,Grep"; // maker and checker
const TOOLS_READ: &str = "Read,Glob,Grep"; // red team reads files, runs nothing
const WEB_TOOLS: [&str; 2] = ["WebSearch", "WebFetch"];
const WEB_ROLES: [&str; 3] = ["maker", "checker", "redteam"];
const WATCH_EVERY: Duration = Duration::from_millis(500); // how often the watchdog checks the deadline and the cancel signal
const STRAGGLER_GRACE: Duration = Duration::from_secs(2); // after the main process exits, wait this long for stdout to close
const MIN_BUDGET_USD: f64 = 0.01;
const STDERR_KEEP: usize = 64 * 1024; // only the end of stderr is ever needed
const SOCKETS: &str = "/run"; // where the computer's services listen; Claude Code's own read block leaves it open

pub const NOT_INSTALLED: &str = "Claude Code is not installed.";
pub const SANDBOX_MISSING: &str = "The sandbox is required but bubblewrap and socat are not installed.";

pub struct ClaudeCodeBackend {
    cfg: AgentConfig,
    settings: Settings,
    guard: Arc<Guard>,
    machine: Arc<Machine>,
}

impl ClaudeCodeBackend {
    pub fn new(cfg: &AgentConfig, settings: &Settings, guard: Arc<Guard>, machine: Arc<Machine>) -> ClaudeCodeBackend {
        ClaudeCodeBackend { cfg: cfg.clone(), settings: settings.clone(), guard, machine }
    }

    /// The program named by CLAUDE_CODE_BIN (or "claude"), found on the machine's PATH.
    fn claude_program(&self) -> Option<String> {
        let name = non_empty(self.machine.env.get("CLAUDE_CODE_BIN").map(String::as_str)).unwrap_or("claude");
        self.machine.which(name)
    }

    /// The command line, program first (Python's `_argv`).
    fn argv(&self, exe: &str, call: &AgentCall, settings_path: &str) -> Vec<String> {
        let model = non_empty(call.model.as_deref()).or(non_empty(self.cfg.model.as_deref())).unwrap_or("opus");
        let mut argv = vec![exe.to_string()];
        argv.extend(["-p", "--output-format", "stream-json", "--verbose", "--model"].map(String::from));
        argv.push(model.to_string());
        argv.extend(["--permission-mode", "dontAsk", "--safe-mode", "--no-session-persistence", "--tools"].map(String::from));
        argv.push(tools_for(call));
        if let Some(schema) = &call.schema {
            argv.push("--json-schema".into());
            argv.push(py::dumps(schema));
        }
        if let Some(budget) = call.max_budget_usd {
            argv.push("--max-budget-usd".into());
            argv.push(format!("{:.2}", budget.max(MIN_BUDGET_USD)));
        }
        if let Some(effort) = non_empty(self.cfg.effort.as_deref()) {
            argv.push("--effort".into());
            argv.push(effort.to_string());
        }
        argv.push("--settings".into());
        argv.push(settings_path.to_string());
        argv
    }

    /// The call's own try: the program, the settings file, and the process. Never fails: what goes wrong is in the result.
    fn execute(&self, call: &AgentCall, exe: &str, transcript: &Path, settings_path: &Path,
               on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        let started = Instant::now();
        let transcript_text = transcript.to_string_lossy().into_owned();
        let mut log = match OpenOptions::new().create(true).append(true).open(transcript) {
            Ok(file) => file,
            Err(e) => return stopped(format!("could not write the transcript: {e}"), 0.0, &transcript_text),
        };
        let argv = self.argv(exe, call, &settings_path.to_string_lossy());

        // Waiting for memory: the note goes to the listener, and the time limit starts only once the job may run.
        let wait_note = |text: &str| {
            if let Some(listen) = on_event {
                listen(text);
            }
        };
        let kind = if call.role == "council" { Kind::Seat } else { Kind::Agent };
        let Some(job) = self.guard.start(kind, &call.task_id, call.cancel.as_deref(), Some(&wait_note)) else {
            return stopped("cancelled: the lease was lost".into(), started.elapsed().as_secs_f64(), &transcript_text);
        };

        let mut vars = self.machine.agent_env();
        if call.role != "council" {
            for (name, value) in thread_vars(&self.guard) {
                vars.entry(name.to_string()).or_insert(value);
            }
        }
        let mut command = Command::new(exe);
        command
            .args(argv.get(1..).unwrap_or_default())
            .current_dir(&call.workdir)
            .env_clear()
            .envs(&vars)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: setsid only changes the session of the child process, which is between fork and exec here.
        unsafe {
            command.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
        job.enter(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return stopped(format!("could not start Claude Code: {e}"), 0.0, &transcript_text),
        };

        let deadline = Instant::now() + Duration::try_from_secs_f64(call.timeout_s).unwrap_or(Duration::ZERO);
        let sup = supervise(&mut child, call, deadline, &job, &mut log, on_event);
        let duration = started.elapsed().as_secs_f64();
        let kills = job.memory_kills();
        let mut result = settle(call, &sup, kills, job.limit(), duration, &transcript_text);
        result.memory_kills = kills;
        result.memory_peak = job.peak();
        result
    }
}

impl AgentBackend for ClaudeCodeBackend {
    fn name(&self) -> &str { "claude-code" }
    fn family(&self) -> &str { &self.cfg.family }

    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        let workdir = PathBuf::from(&call.workdir);
        let transcript = workdir.join("transcript.jsonl");
        let transcript_text = transcript.to_string_lossy().into_owned();
        if let Err(e) = fs::create_dir_all(&workdir) {
            return stopped(format!("could not make the folder {}: {e}", workdir.display()), 0.0, &transcript_text);
        }

        let mode = if SANDBOX_MODES.contains(&self.settings.sandbox.as_str()) { self.settings.sandbox.as_str() } else { "auto" };
        if mode == "required" && !self.machine.sandbox_available() {
            return stopped(SANDBOX_MISSING.into(), 0.0, &transcript_text);
        }
        let sandbox_ok = mode != "off" && self.machine.sandbox_available();
        let settings = settings_for(call, &self.settings.sandbox_domains, &self.machine, sandbox_ok);

        let Some(exe) = self.claude_program() else {
            return AgentResult { unavailable: true, ..stopped(NOT_INSTALLED.into(), 0.0, &transcript_text) };
        };

        // The settings go to a private file, not the command line. It is deleted when the call ends, however it ends.
        let settings_file = match SettingsFile::create(&settings) {
            Ok(file) => file,
            Err(e) => return stopped(format!("could not write the settings file: {e}"), 0.0, &transcript_text),
        };
        self.execute(call, &exe, &transcript, &settings_file.0, on_event)
    }
}

// ───────────────────────── the command line's rules ─────────────────────────

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.is_empty())
}

fn tools_for(call: &AgentCall) -> String {
    let base = match call.role.as_str() {
        "maker" | "checker" => TOOLS_WRITE,
        "redteam" => TOOLS_READ,
        _ => return String::new(), // council answers only
    };
    let mut tools = base.to_string();
    if call.web && WEB_ROLES.contains(&call.role.as_str()) {
        tools.push(',');
        tools.push_str(&WEB_TOOLS.join(","));
    }
    tools
}

/// Permission rules that let the role work. Anything not listed is refused (dontAsk).
fn allow_rules(call: &AgentCall) -> Vec<String> {
    let mut rules: Vec<String> = match call.role.as_str() {
        "maker" | "checker" => vec![
            "Bash".into(),
            "Read".into(),
            "Glob".into(),
            "Grep".into(),
            format!("Edit(/{}/**)", resolve(&call.workdir).display()),
        ],
        "redteam" => ["Read", "Glob", "Grep"].map(String::from).to_vec(),
        _ => Vec::new(),
    };
    if call.web && WEB_ROLES.contains(&call.role.as_str()) {
        rules.extend(WEB_TOOLS.map(String::from));
    }
    rules
}

/// Claude Code permission rules that keep the agent out of each path.
///
/// Every path gets Read and Edit on itself and on everything under it. A folder may not exist yet when the call
/// starts (a checker folder is made later), so the folder rule is never left out. An existing regular file gets only
/// the rules on itself. An absolute path /a/b becomes //a/b in the rule.
fn deny_rules(denied: &[String]) -> Vec<String> {
    let mut rules = Vec::new();
    for raw in denied {
        let abs = resolve(Path::new(raw)).to_string_lossy().into_owned();
        let p = abs.trim_end_matches('/');
        rules.push(format!("Read(/{p})"));
        rules.push(format!("Edit(/{p})"));
        if !Path::new(p).is_file() {
            rules.push(format!("Read(/{p}/**)"));
            rules.push(format!("Edit(/{p}/**)"));
        }
    }
    rules
}

/// The call's denied paths and the person's secret paths, without repeats, in order.
fn denied_paths(call: &AgentCall, machine: &Machine) -> Vec<String> {
    unique(call.deny_paths.iter().cloned().chain(machine.secret_paths()))
}

/// The --settings object for one call: allow and deny rules, and the sandbox block when it applies (`sandbox_ok`: the
/// machine has bubblewrap and socat, and mode is not "off").
fn settings_for(call: &AgentCall, domains: &[String], machine: &Machine, sandbox_ok: bool) -> Value {
    let denied = denied_paths(call, machine);
    let mut settings = json!({"permissions": {"allow": allow_rules(call), "deny": deny_rules(&denied)}});
    if sandbox_ok {
        settings["permissions"]["blockReadsOutsideWorkingDirectories"] = json!(true); // Claude Code 2.1.257 or later
        settings["sandbox"] = sandbox_block(call, &denied, domains, machine);
    }
    settings
}

/// The sandbox block: what the shell may read and what it may not, and the network domains it may reach.
fn sandbox_block(call: &AgentCall, denied: &[String], domains: &[String], machine: &Machine) -> Value {
    // a council seat may read nothing and has no shell, so it gets no launchers either
    let shown: Vec<String> = if call.read_paths.is_empty() {
        Vec::new()
    } else {
        call.read_paths.iter().cloned().chain([machine.agent_bin().to_string_lossy().into_owned()]).collect()
    };
    let readable = unique(shown.iter().flat_map(|raw| [raw.clone(), resolve(Path::new(raw)).to_string_lossy().into_owned()]));
    let mut shut: Vec<String> = denied.iter().map(|p| resolve(Path::new(p)).to_string_lossy().into_owned()).collect();
    let workdir = resolve(&call.workdir);
    let reachable = iter::once(workdir.as_path()).chain(readable.iter().map(Path::new)).any(|p| p.starts_with(SOCKETS));
    if !reachable {
        shut.push(SOCKETS.to_string());
    }
    json!({
        "enabled": true,
        "autoAllowBashIfSandboxed": true,
        "allowUnsandboxedCommands": false,
        "failIfUnavailable": true,
        "filesystem": {"denyRead": shut, "allowRead": readable},
        "network": {"allowedDomains": domains},
    })
}

/// The absolute path with links resolved, as Python's Path.resolve(): a part that does not exist yet is kept as it is.
fn resolve(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
    };
    let mut existing = abs.as_path();
    let mut missing: Vec<&OsStr> = Vec::new();
    loop {
        if let Ok(real) = existing.canonicalize() {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return abs,
        }
    }
}

fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// The settings file, deleted when this value is dropped: the call ends, however it ends.
struct SettingsFile(PathBuf);

impl SettingsFile {
    /// Writes the settings to a new private file (mode 0600) in the temp folder. Never in the call's folder.
    fn create(settings: &Value) -> io::Result<SettingsFile> {
        let path = env::temp_dir().join(format!("factory-claude-settings-{}.json", token_hex(16)));
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        let holder = SettingsFile(path); // from here on a failed write removes the file
        file.set_permissions(Permissions::from_mode(0o600))?;
        file.write_all(py::dumps(settings).as_bytes())?;
        Ok(holder)
    }
}

impl Drop for SettingsFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// ───────────────────────── the process ─────────────────────────

/// What the watchdog and the readers found while the process ran.
struct Supervised {
    result_event: Option<Value>,
    last_rate: Option<Value>,
    status: Option<ExitStatus>,
    stderr: String,
    cancelled: bool,
    timed_out: bool,
}

/// Runs the process until it ends (or is stopped), reads its output and keeps every line. Every thread is joined before
/// this returns, and the whole group is killed by then.
fn supervise(child: &mut Child, call: &AgentCall, deadline: Instant, job: &Job, log: &mut File,
             on_event: Option<&(dyn Fn(&str) + Sync)>) -> Supervised {
    let pid = child.id() as i32;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let finished = Signal::new(); // set when this call is over; stops the watchdog
    let cancelled = AtomicBool::new(false);
    let timed_out = AtomicBool::new(false);
    let (lines_tx, lines_rx) = mpsc::channel::<String>();

    std::thread::scope(|s| {
        s.spawn(|| watch(&finished, call.cancel.as_deref(), deadline, pid, &cancelled, &timed_out));
        s.spawn(|| write_prompt(stdin, &call.prompt)); // on its own thread, so a large prompt cannot block the loop
        s.spawn(|| read_lines(stdout, lines_tx)); // the loop below can always give up on it
        let stderr_reader = s.spawn(|| read_tail(stderr));

        let (result_event, last_rate) = read_events(child, &lines_rx, log, on_event);
        finished.set();
        kill_group(pid); // no process of this call outlives the call
        job.stop();
        let status = child.wait().ok();
        Supervised {
            result_event,
            last_rate,
            status,
            stderr: stderr_reader.join().unwrap_or_default(),
            cancelled: cancelled.load(Ordering::SeqCst),
            timed_out: timed_out.load(Ordering::SeqCst),
        }
    })
}

/// The watchdog: kills the group when the time limit passes or when the call is cancelled.
fn watch(finished: &Signal, cancel: Option<&Signal>, deadline: Instant, pid: i32, cancelled: &AtomicBool,
         timed_out: &AtomicBool) {
    while !finished.is_set() {
        if cancel.is_some_and(Signal::is_set) {
            cancelled.store(true, Ordering::SeqCst);
            kill_group(pid);
            return;
        }
        if Instant::now() >= deadline {
            timed_out.store(true, Ordering::SeqCst);
            kill_group(pid);
            return;
        }
        finished.wait(WATCH_EVERY.as_secs_f64());
    }
}

/// Always the group, never only the main process: a grandchild may keep stdout open.
fn kill_group(pid: i32) {
    // SAFETY: killpg only sends SIGKILL to a process group; a group that is already gone is an error we ignore.
    let _ = unsafe { libc::killpg(pid, libc::SIGKILL) };
}

fn write_prompt(stdin: Option<ChildStdin>, prompt: &str) {
    if let Some(mut stdin) = stdin {
        // A process that died early shows its exit status later; a broken pipe is not an error here.
        let _ = stdin.write_all(prompt.as_bytes());
    }
}

/// Sends each line of stdout to the loop. Ends when the stream ends, and then the sender is dropped.
fn read_lines(stdout: Option<ChildStdout>, lines: mpsc::Sender<String>) {
    let Some(stdout) = stdout else { return };
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if lines.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                    return;
                }
            }
        }
    }
}

/// Keeps the last 64 KB of stderr: only its end is ever read.
fn read_tail(stderr: Option<ChildStderr>) -> String {
    let Some(mut stream) = stderr else { return String::new() };
    let mut kept: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > STDERR_KEEP {
                    let cut = kept.len() - STDERR_KEEP;
                    kept.drain(..cut);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// The loop of the call's thread: keeps each line in the transcript, passes readable lines to the listener, and
/// returns the result event and the last rate-limit note. It ends when the stream ends, or a little after the process
/// has left and nothing more comes.
fn read_events(child: &mut Child, lines: &Receiver<String>, log: &mut File,
               on_event: Option<&(dyn Fn(&str) + Sync)>) -> (Option<Value>, Option<Value>) {
    let mut seen = Seen::default();
    let mut gone_at: Option<Instant> = None;
    loop {
        match lines.recv_timeout(WATCH_EVERY) {
            Ok(raw) => seen.take_line(&raw, log, on_event),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    let gone = *gone_at.get_or_insert_with(Instant::now);
                    if gone.elapsed() > STRAGGLER_GRACE {
                        break; // the main process left and nothing else is writing
                    }
                }
            }
        }
    }
    (seen.result, seen.rate)
}

#[derive(Default)]
struct Seen {
    result: Option<Value>,
    rate: Option<Value>,
}

impl Seen {
    fn take_line(&mut self, raw: &str, log: &mut File, on_event: Option<&(dyn Fn(&str) + Sync)>) {
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            return;
        }
        let _ = writeln!(log, "{line}");
        let Ok(event) = serde_json::from_str::<Value>(line) else { return };
        if !event.is_object() {
            return;
        }
        if event["type"] == "rate_limit_event" {
            self.rate = event.get("rate_limit_info").filter(|info| info.is_object()).cloned();
            return;
        }
        if let Some(listen) = on_event {
            for text in describe(&event) {
                // a broken listener must not strand the process
                let _ = catch_unwind(AssertUnwindSafe(|| listen(&text)));
            }
        }
        if event["type"] == "result" {
            self.result = Some(event);
        }
    }
}

/// Short readable lines for on_event: tool calls and text from assistant messages.
fn describe(event: &Value) -> Vec<String> {
    if event["type"] != "assistant" {
        return Vec::new();
    }
    let content = event.get("message").and_then(|m| m.get("content")).and_then(Value::as_array);
    let mut lines = Vec::new();
    for block in content.into_iter().flatten() {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let name = block.get("name").map_or_else(|| "tool".to_string(), py::str_of);
                let input = match block.get("input") {
                    Some(inp @ (Value::Object(_) | Value::Array(_))) => py::dumps_text(inp),
                    Some(other) if py::truthy(other) => py::str_of(other),
                    _ => String::new(),
                };
                lines.push(format!("{name}: {}", short(&input)));
            }
            Some("text") => lines.push(short(&block.get("text").map_or_else(String::new, py::str_of))),
            _ => {}
        }
    }
    lines.retain(|line| !line.is_empty());
    lines
}

/// The text on one line, at most 120 characters.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    py::head(&line, 120).to_string()
}

// ───────────────────────── the result ─────────────────────────

fn stopped(error: String, duration: f64, transcript: &str) -> AgentResult {
    AgentResult {
        ok: false,
        error: Some(error),
        duration_s: duration,
        transcript_path: Some(transcript.to_string()),
        ..Default::default()
    }
}

/// The result of a call whose process is over: cancelled, timed out, stopped for memory, away, failed, or the answer.
fn settle(call: &AgentCall, sup: &Supervised, kills: u64, limit: u64, duration: f64, transcript: &str) -> AgentResult {
    if sup.cancelled {
        return stopped("cancelled: the lease was lost".into(), duration, transcript);
    }
    if sup.timed_out {
        return stopped(format!("timed out after {} s", py::fmt_g(call.timeout_s)), duration, transcript);
    }
    let Some(event) = &sup.result_event else {
        return no_result(sup, kills, limit, duration, transcript);
    };
    result_of(call, event, duration, transcript, sup.last_rate.as_ref(), &sup.stderr)
}

/// The claude program ended without a result event.
fn no_result(sup: &Supervised, kills: u64, limit: u64, duration: f64, transcript: &str) -> AgentResult {
    if kills > 0 {
        let gb = limit as f64 / GB as f64;
        let error = format!("Claude Code was stopped: the agent and its programs used more than {gb:.1} GB of memory.");
        return stopped(error, duration, transcript);
    }
    let stderr = sup.stderr.as_str();
    if let Some(reason) = away_reason(stderr, None, rejected(sup.last_rate.as_ref()), "Claude", "claude") {
        return AgentResult {
            unavailable: true,
            retry_at: retry_at(sup.last_rate.as_ref()),
            ..stopped(reason, duration, transcript)
        };
    }
    let tail = if stderr.is_empty() { "(no stderr)" } else { py::tail(stderr, 2000) };
    let code = exit_code(sup.status);
    stopped(format!("Claude Code exit {code} with no result event: {tail}"), duration, transcript)
}

/// The exit code as Python reports it: the negative signal number when a signal stopped the process.
fn exit_code(status: Option<ExitStatus>) -> i32 {
    status.and_then(|s| s.code().or_else(|| s.signal().map(|n| -n))).unwrap_or(-1)
}

fn rejected(rate: Option<&Value>) -> bool {
    rate.and_then(|r| r.get("status")).and_then(Value::as_str) == Some("rejected")
}

/// The unix time a rejected rate limit resets, or None when the service did not say.
fn retry_at(rate: Option<&Value>) -> Option<f64> {
    if !rejected(rate) {
        return None;
    }
    match rate?.get("resetsAt")? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The answer of a call that ended with a result event.
fn result_of(call: &AgentCall, event: &Value, duration: f64, transcript: &str, last_rate: Option<&Value>,
             stderr: &str) -> AgentResult {
    let is_error = event.get("is_error").is_some_and(py::truthy);
    let subtype = event.get("subtype").cloned().unwrap_or(Value::Null);
    let text = event.get("result").filter(|v| py::truthy(v)).map_or_else(String::new, py::str_of);
    let cost = event.get("total_cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
    let model = event.get("modelUsage").and_then(Value::as_object).and_then(|usage| {
        (usage.len() == 1).then(|| usage.keys().next().cloned()).flatten()
    });
    let ok = !is_error && subtype.as_str() == Some("success");

    if !ok {
        // A budget stop is the call's own limit, never the service being away.
        if subtype.as_str() != Some("error_max_budget_usd") {
            let status = event.get("api_error_status");
            if let Some(reason) = away_reason(&format!("{text}\n{stderr}"), status, rejected(last_rate), "Claude", "claude") {
                return AgentResult {
                    ok: false,
                    text,
                    cost_usd: cost,
                    duration_s: duration,
                    error: Some(reason),
                    unavailable: true,
                    retry_at: retry_at(last_rate),
                    transcript_path: Some(transcript.to_string()),
                    model,
                    ..Default::default()
                };
            }
        }
        let error = format!("Claude Code finished with subtype {}: {}", py::repr(&subtype), py::tail(&text, 2000));
        return failed(text, cost, duration, error, transcript, model);
    }

    let data = event.get("structured_output");
    if call.schema.is_some() && !data.is_some_and(Value::is_object) {
        return failed(text, cost, duration, "no structured output".into(), transcript, model);
    }
    AgentResult {
        ok: true,
        data: data.filter(|d| d.is_object()).cloned(),
        text,
        cost_usd: cost,
        duration_s: duration,
        transcript_path: Some(transcript.to_string()),
        model,
        ..Default::default()
    }
}

fn failed(text: String, cost: f64, duration: f64, error: String, transcript: &str, model: Option<String>) -> AgentResult {
    AgentResult {
        ok: false,
        text,
        cost_usd: cost,
        duration_s: duration,
        error: Some(error),
        transcript_path: Some(transcript.to_string()),
        model,
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "claude_code_tests.rs"]
mod tests;
