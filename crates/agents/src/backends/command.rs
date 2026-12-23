//! Any other vendor's command-line tool.
//!
//! cfg.command is an argv list. Each item may contain {prompt_file}, {workdir}, {model} and {schema_file}, which are
//! filled in. The command runs with cwd = workdir in its own session (so it has no terminal). The answer is the LAST
//! top-level JSON object found anywhere in stdout (multi-line and inside ```json fences too). The call is ok only when
//! the exit code is 0 and such an object was found. When the schema is set it is appended to the prompt text. A non-zero
//! exit whose output says the service is away (usage limit, login, outage) is unavailable, not failed.
//!
//! All of stdout is written to transcript.txt while it is read. For the answer only its last 64 MB are kept; when that
//! part was cut, only an object that starts a whole line of the kept part counts.

use crate::backends::away::away_reason;
use crate::backends::thread_vars;
use crate::machine::Machine;
use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, Settings};
use factory_core::py;
use factory_guard::{Guard, Job, Kind};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const SCHEMA_NOTE: &str = "Answer with one JSON object matching this schema:\n";
/// How often the output and the exit are looked at while the command runs. A cancel is seen at once, whatever this is.
const POLL_EVERY_S: f64 = 0.02;
/// The most of stdout kept for the answer: its last part.
const KEEP_OUTPUT: usize = 64 << 20;
/// The most of stderr kept: its last part (only its end is ever shown).
const KEEP_ERRORS: usize = 4 << 20;
/// Kept text may grow this much past its limit before it is cut, so that cutting is not done for every read.
const SLACK: usize = 4 << 20;
const CANCELLED: &str = "cancelled: the lease was lost";
const LONG_OUTPUT: &str = "the output was longer than 64 MB, and its end holds no JSON object";

pub struct CommandBackend {
    cfg: AgentConfig,
    guard: Arc<Guard>,
    machine: Arc<Machine>,
}

impl CommandBackend {
    pub fn new(cfg: &AgentConfig, _settings: &Settings, guard: Arc<Guard>, machine: Arc<Machine>) -> CommandBackend {
        CommandBackend {
            cfg: cfg.clone(),
            guard,
            machine,
        }
    }

    /// Writes the prompt and the schema into the folder, and returns the command with its placeholders filled in.
    fn write_inputs(&self, call: &AgentCall) -> Result<Vec<String>, String> {
        let workdir = &call.workdir;
        let command = match &self.cfg.command {
            Some(command) if !command.is_empty() => command,
            _ => return Err("command backend has no cfg.command".into()),
        };
        let mut prompt_text = call.prompt.clone();
        if let Some(schema) = call.schema.as_ref().filter(|s| py::truthy(s)) {
            prompt_text += &format!("\n\n{SCHEMA_NOTE}{}", py::dumps(schema));
        }
        let prompt_file = workdir.join("prompt.txt");
        let schema_file = workdir.join("schema.json");
        let schema = call.schema.clone().unwrap_or_else(|| json!({}));
        write_text(&prompt_file, &prompt_text)?;
        write_text(&schema_file, &py::dumps_pretty(&schema, false, true))?;

        let model = non_empty(&call.model)
            .or_else(|| non_empty(&self.cfg.model))
            .unwrap_or_default();
        let subs = [
            ("{prompt_file}", prompt_file.to_string_lossy().into_owned()),
            ("{workdir}", workdir.to_string_lossy().into_owned()),
            ("{model}", model),
            ("{schema_file}", schema_file.to_string_lossy().into_owned()),
        ];
        Ok(command
            .iter()
            .map(|item| subs.iter().fold(item.clone(), |text, (key, value)| text.replace(key, value)))
            .collect())
    }

    /// Runs the command, watches it until it ends, is cancelled or runs out of time, and reads its answer.
    fn execute(&self, call: &AgentCall, argv: &[String], started: Instant, job: &Job) -> AgentResult {
        let transcript = call.workdir.join("transcript.txt");
        let transcript_path = transcript.to_string_lossy().into_owned();
        let Some((program, args)) = argv.split_first() else {
            return failed("command backend has no cfg.command");
        };
        let file = match File::create(&transcript) {
            Ok(file) => file,
            Err(e) => return failed(format!("could not write {}: {e}", transcript.display())),
        };

        let mut vars = self.machine.agent_env();
        if call.role != "council" {
            for (name, value) in thread_vars(&self.guard) {
                vars.entry(name.to_string()).or_insert(value);
            }
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&call.workdir)
            .env_clear()
            .envs(&vars)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: setsid only changes the session of the child process, which is between fork and exec here. The
        // command gets no controlling terminal, so a program that opens /dev/tty cannot wait for a person.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        job.enter(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                return failed_after(format!("could not run command: {e}: {}", py::repr_str(program)), started);
            }
        };
        let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
            kill_group(&child);
            return failed_after("could not read the output of the command".into(), started);
        };
        let out_rx = spawn_reader(out_pipe, KEEP_OUTPUT, Some((file, transcript.clone())));
        let err_rx = spawn_reader(err_pipe, KEEP_ERRORS, None);
        let (Ok(out_rx), Ok(err_rx)) = (out_rx, err_rx) else {
            kill_group(&child);
            return failed_after("could not start a thread to read the output".into(), started);
        };

        // the time limit starts once the job may run
        let deadline = Instant::now() + Duration::try_from_secs_f64(call.timeout_s.clamp(0.0, 1e9)).unwrap_or_default();
        let mut out: Option<Received> = None;
        let mut err: Option<Received> = None;
        let mut status: Option<ExitStatus> = None;
        let (mut cancelled, mut timed_out) = (false, false);
        loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(done) => status = done,
                    Err(e) => {
                        kill_group(&child);
                        let _ = child.wait();
                        return failed_after(format!("could not wait for the command: {e}"), started);
                    }
                }
            }
            out = out.or_else(|| out_rx.try_recv().ok());
            err = err.or_else(|| err_rx.try_recv().ok());
            if status.is_some() && out.is_some() && err.is_some() {
                break;
            }
            if call.cancel.as_ref().is_some_and(|c| c.is_set()) {
                cancelled = true;
            } else if Instant::now() >= deadline {
                timed_out = true;
            }
            if cancelled || timed_out {
                break;
            }
            wait_a_moment(call);
        }

        let (out, err) = if cancelled || timed_out {
            kill_group(&child);
            let _ = child.wait();
            // whatever arrives in five seconds; if one stream does not close, neither is read
            let limit = Instant::now() + Duration::from_secs(5);
            let out = out.or_else(|| out_rx.recv_timeout(until(limit)).ok());
            let err = err.or_else(|| err_rx.recv_timeout(until(limit)).ok());
            match (out, err) {
                (Some(out), Some(err)) => (out, err),
                _ => (Received::default(), Received::default()),
            }
        } else {
            (out.unwrap_or_default(), err.unwrap_or_default())
        };
        let duration = started.elapsed().as_secs_f64();
        if let Some(error) = out.write_error.clone() {
            return failed_after(error, started);
        }
        if cancelled {
            return AgentResult {
                ok: false,
                error: Some(CANCELLED.into()),
                duration_s: duration,
                transcript_path: Some(transcript_path),
                ..Default::default()
            };
        }
        if timed_out {
            return AgentResult {
                ok: false,
                error: Some(format!("timed out after {} s", py::fmt_g(call.timeout_s))),
                duration_s: duration,
                transcript_path: Some(transcript_path),
                ..Default::default()
            };
        }

        let stdout = out.text;
        let stderr = err.text;
        let partial = out.cut && !out.line_start;
        let data = last_json_object(&stdout, partial);
        let code = status.map_or(0, exit_code);
        if code != 0 {
            let name = Path::new(program)
                .file_name()
                .map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let reason = away_reason(&format!("{stderr}\n{stdout}"), None, false, &name, &name);
            let text = stdout.trim().to_string();
            return match reason {
                // the service could not work: held, not a failed try
                Some(reason) => AgentResult {
                    ok: false,
                    unavailable: true,
                    error: Some(reason),
                    data: data.map(Value::Object),
                    text,
                    duration_s: duration,
                    transcript_path: Some(transcript_path),
                    ..Default::default()
                },
                None => AgentResult {
                    ok: false,
                    data: data.map(Value::Object),
                    text,
                    duration_s: duration,
                    error: Some(format!("command exit {code}: {}", py::tail(&stderr, 2000))),
                    transcript_path: Some(transcript_path),
                    ..Default::default()
                },
            };
        }
        let Some(data) = data else {
            let error = if out.cut {
                LONG_OUTPUT.to_string()
            } else {
                let tail = if stderr.is_empty() {
                    py::tail(&stdout, 2000)
                } else {
                    py::tail(&stderr, 2000)
                };
                format!("no JSON object in command output: {tail}")
            };
            return AgentResult {
                ok: false,
                error: Some(error),
                duration_s: duration,
                transcript_path: Some(transcript_path),
                ..Default::default()
            };
        };
        AgentResult {
            ok: true,
            data: Some(Value::Object(data)),
            text: stdout.trim().to_string(),
            duration_s: duration,
            transcript_path: Some(transcript_path),
            model: non_empty(&call.model).or_else(|| self.cfg.model.clone()),
            ..Default::default()
        }
    }
}

impl AgentBackend for CommandBackend {
    fn name(&self) -> &str {
        "command"
    }
    fn family(&self) -> &str {
        &self.cfg.family
    }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        let started = Instant::now();
        if let Err(e) = fs::create_dir_all(&call.workdir) {
            return failed(format!("could not make the folder {}: {e}", call.workdir.display()));
        }
        let argv = match self.write_inputs(call) {
            Ok(argv) => argv,
            Err(error) => return failed(error),
        };
        // a council seat only thinks and writes; any other agent runs programs
        let kind = if call.role == "council" { Kind::Seat } else { Kind::Agent };
        let on_wait = |sentence: &str| {
            if let Some(on_event) = on_event {
                on_event(sentence);
            }
        };
        let Some(job) = self.guard.start(kind, &call.task_id, call.cancel.as_deref(), Some(&on_wait)) else {
            // cancelled while it waited for memory: the same as a cancelled call
            let transcript = call.workdir.join("transcript.txt");
            if let Err(error) = write_text(&transcript, "") {
                return failed(error);
            }
            return AgentResult {
                ok: false,
                error: Some(CANCELLED.into()),
                duration_s: started.elapsed().as_secs_f64(),
                transcript_path: Some(transcript.to_string_lossy().into_owned()),
                ..Default::default()
            };
        };
        let mut result = self.execute(call, &argv, started, &job);
        result.memory_kills = job.memory_kills();
        result.memory_peak = job.peak();
        result
    }
}

fn failed(error: impl Into<String>) -> AgentResult {
    AgentResult {
        ok: false,
        error: Some(error.into()),
        ..Default::default()
    }
}

fn failed_after(error: String, started: Instant) -> AgentResult {
    AgentResult {
        ok: false,
        error: Some(error),
        duration_s: started.elapsed().as_secs_f64(),
        ..Default::default()
    }
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value.clone().filter(|text| !text.is_empty())
}

/// The last top-level {...} that parses as JSON (Python's json.loads, so NaN and the like count too). An object inside
/// another one is never taken, also when the outer one does not parse. When `partial`, the beginning of the text was cut
/// away, and only an object that starts a whole line counts.
fn last_json_object(text: &str, partial: bool) -> Option<Map<String, Value>> {
    let from = if partial { text.find('\n').map_or(text.len(), |at| at + 1) } else { 0 };
    let braces = top_level_braces(text.as_bytes(), from);
    let whole = |start: usize| !partial || text.as_bytes()[start - 1] == b'\n';
    braces.iter().rev().filter(|(start, _)| whole(*start)).find_map(|&(start, end)| match py::loads(&text[start..end]) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    })
}

/// Where the outermost {...} of the text start and end, found in one pass, so that a long output full of loose braces
/// takes no longer than any other. JSON has no line end inside a string, so a stray quote counts for its own line only.
fn top_level_braces(bytes: &[u8], from: usize) -> VecDeque<(usize, usize)> {
    let mut open: VecDeque<usize> = VecDeque::new();
    let mut closed: VecDeque<(usize, usize)> = VecDeque::new();
    let mut in_text = false;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => in_text = false,
            b'\\' if in_text => i += 1,
            b'"' if !open.is_empty() => in_text = !in_text,
            b'{' if !in_text => push_last(&mut open, i),
            b'}' if !in_text => {
                if let Some(start) = open.pop_back() {
                    while closed.back().is_some_and(|&(inner, _)| inner > start) {
                        closed.pop_back();
                    }
                    push_last(&mut closed, (start, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    closed
}

/// Adds to the end and forgets the oldest beyond 100,000: the answer is the last object, and memory stays small.
fn push_last<T>(list: &mut VecDeque<T>, item: T) {
    if list.len() == 100_000 {
        list.pop_front();
    }
    list.push_back(item);
}

/// What a stream gave: its text as Python reads it (line ends as \n), and whether its beginning was cut away.
#[derive(Default)]
struct Received {
    text: String,
    /// the start of the text was cut away (more than `keep` came)
    cut: bool,
    /// the kept text starts at the beginning of a line
    line_start: bool,
    write_error: Option<String>,
}

/// Reads a stream to its end on a thread. The text is sent when the stream closes.
fn spawn_reader<R: Read + Send + 'static>(
    pipe: R,
    keep: usize,
    transcript: Option<(File, std::path::PathBuf)>,
) -> io::Result<Receiver<Received>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("command-output".into()).spawn(move || {
        let received = read_stream(pipe, keep, transcript);
        let _ = tx.send(received);
    })?;
    Ok(rx)
}

fn read_stream<R: Read>(mut pipe: R, keep: usize, transcript: Option<(File, std::path::PathBuf)>) -> Received {
    let mut reader = Reader {
        kept: String::new(),
        keep,
        cut: false,
        line_start: false,
        file: transcript,
        write_error: None,
    };
    let mut pending = Vec::new();
    let mut after_cr = false;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                pending.extend_from_slice(&chunk[..n]);
                let text = decode(&mut pending, false);
                reader.push(&normalize(&text, &mut after_cr, false));
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let text = decode(&mut pending, true);
    reader.push(&normalize(&text, &mut after_cr, true));
    reader.finish()
}

struct Reader {
    kept: String,
    keep: usize,
    cut: bool,
    line_start: bool,
    file: Option<(File, std::path::PathBuf)>,
    write_error: Option<String>,
}

impl Reader {
    fn push(&mut self, text: &str) {
        if let Some((file, path)) = &mut self.file
            && self.write_error.is_none()
            && let Err(e) = file.write_all(text.as_bytes())
        {
            self.write_error = Some(format!("could not write {}: {e}", path.display()));
        }
        self.kept.push_str(text);
        if self.kept.len() > self.keep + SLACK {
            self.cut_to_keep();
        }
    }

    /// Drops the oldest text so that the kept part is `keep` bytes long, and notes whether it starts a line.
    fn cut_to_keep(&mut self) {
        let mut at = self.kept.len() - self.keep;
        while !self.kept.is_char_boundary(at) {
            at += 1;
        }
        self.line_start = self.kept[..at].chars().next_back() == Some('\n');
        self.kept.drain(..at);
        self.cut = true;
    }

    fn finish(mut self) -> Received {
        if self.kept.len() > self.keep {
            self.cut_to_keep();
        }
        Received {
            text: self.kept,
            cut: self.cut,
            line_start: self.line_start,
            write_error: self.write_error,
        }
    }
}

/// Text from the bytes of a stream, as Python decodes them with errors="replace". A character cut by the end of a
/// chunk waits for the next chunk (`pending` keeps it), unless this is the end.
fn decode(pending: &mut Vec<u8>, end: bool) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                out.push_str(text);
                pending.clear();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if let Ok(text) = std::str::from_utf8(&pending[..valid]) {
                    out.push_str(text);
                }
                match e.error_len() {
                    Some(len) => {
                        out.push('\u{FFFD}');
                        pending.drain(..valid + len);
                    }
                    None if end => {
                        out.push('\u{FFFD}');
                        pending.clear();
                        break;
                    }
                    None => {
                        pending.drain(..valid);
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Python's text mode: \r\n and a lone \r both become \n. A \r at the end of a chunk waits for the next one.
fn normalize(text: &str, after_cr: &mut bool, end: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if *after_cr {
            out.push('\n');
            *after_cr = false;
            if c == '\n' {
                continue;
            }
        }
        if c == '\r' {
            *after_cr = true;
        } else {
            out.push(c);
        }
    }
    if end && *after_cr {
        out.push('\n');
        *after_cr = false;
    }
    out
}

/// Waits a little while the command runs: a cancel ends the wait at once.
fn wait_a_moment(call: &AgentCall) {
    match &call.cancel {
        Some(cancel) => {
            cancel.wait(POLL_EVERY_S);
        }
        None => thread::sleep(Duration::from_secs_f64(POLL_EVERY_S)),
    }
}

fn until(limit: Instant) -> Duration {
    limit.saturating_duration_since(Instant::now())
}

/// Python's returncode: the exit code, or minus the signal that ended the program.
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| status.signal().map_or(0, |signal| -signal))
}

/// Kills the command's whole session (it leads its own, see `setsid` above), like Python's os.killpg.
fn kill_group(child: &Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: killpg only sends a signal; a group that has already gone is an error we ignore.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
