//! Any other vendor's command-line tool.
//!
//! cfg.command is an argv list. Each item may contain {prompt_file}, {workdir}, {model} and {schema_file}, which are
//! filled in. The command runs with cwd = workdir in its own process group. The answer is the LAST top-level JSON object
//! found anywhere in stdout (multi-line and inside ```json fences too). The call is ok only when the exit code is 0 and
//! such an object was found. When the schema is set it is appended to the prompt text. A non-zero exit whose output says
//! the service is away (usage limit, login, outage) is unavailable, not failed.

use crate::backends::away::away_reason;
use crate::machine::Machine;
use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, Settings};
use factory_core::py;
use factory_guard::{Guard, Job, Kind};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::{self, ErrorKind, Read};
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
/// The most output kept from each stream: the last part of it.
const KEEP_OUTPUT: usize = 4 << 20;
const CANCELLED: &str = "cancelled: the lease was lost";

pub struct CommandBackend {
    cfg: AgentConfig,
    settings: Settings,
    guard: Arc<Guard>,
    machine: Arc<Machine>,
}

impl CommandBackend {
    pub fn new(cfg: &AgentConfig, settings: &Settings, guard: Arc<Guard>, machine: Arc<Machine>) -> CommandBackend {
        CommandBackend {
            cfg: cfg.clone(),
            settings: settings.clone(),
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
        let written =
            fs::write(&prompt_file, prompt_text).and_then(|()| fs::write(&schema_file, py::dumps_pretty(&schema, false, true)));
        written.map_err(|e| format!("could not write the prompt: {e}"))?;

        let model = call
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| self.cfg.model.clone().filter(|m| !m.is_empty()))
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
        let Some((program, args)) = argv.split_first() else {
            return failed("command backend has no cfg.command");
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&call.workdir)
            .env_clear()
            .envs(&self.machine.agent_env())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        job.enter(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return failed_after(format!("could not run command: {e}"), started),
        };
        let (Some(out_pipe), Some(err_pipe)) = (child.stdout.take(), child.stderr.take()) else {
            kill_group(&mut child);
            return failed_after("could not read the output of the command".into(), started);
        };
        let (out_rx, err_rx) = match (collect_output(out_pipe), collect_output(err_pipe)) {
            (Ok(out), Ok(err)) => (out, err),
            _ => {
                kill_group(&mut child);
                return failed_after("could not start a thread to read the output".into(), started);
            }
        };

        // the time limit starts once the job may run
        let deadline = Instant::now() + Duration::try_from_secs_f64(call.timeout_s.clamp(0.0, 1e9)).unwrap_or_default();
        let mut out: Option<Vec<u8>> = None;
        let mut err: Option<Vec<u8>> = None;
        let mut status: Option<ExitStatus> = None;
        let (mut cancelled, mut timed_out) = (false, false);
        loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(done) => status = done,
                    Err(e) => {
                        kill_group(&mut child);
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

        let (stdout, stderr) = if cancelled || timed_out {
            kill_group(&mut child);
            let _ = child.wait();
            // whatever arrives in five seconds; if one stream does not close, neither is read
            let limit = Instant::now() + Duration::from_secs(5);
            let out = out.or_else(|| out_rx.recv_timeout(until(limit)).ok());
            let err = err.or_else(|| err_rx.recv_timeout(until(limit)).ok());
            match (out, err) {
                (Some(out), Some(err)) => (out, err),
                _ => (Vec::new(), Vec::new()),
            }
        } else {
            (out.unwrap_or_default(), err.unwrap_or_default())
        };
        let stdout = String::from_utf8_lossy(&stdout).into_owned();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        let duration = started.elapsed().as_secs_f64();
        let transcript_path = Some(transcript.to_string_lossy().into_owned());
        if let Err(e) = fs::write(&transcript, &stdout) {
            return failed_after(format!("could not write the transcript: {e}"), started);
        }

        if cancelled {
            return AgentResult {
                ok: false,
                error: Some(CANCELLED.into()),
                duration_s: duration,
                transcript_path,
                ..Default::default()
            };
        }
        if timed_out {
            return AgentResult {
                ok: false,
                error: Some(format!("timed out after {} s", py::fmt_g(call.timeout_s))),
                duration_s: duration,
                transcript_path,
                ..Default::default()
            };
        }

        let data = last_json_object(&stdout);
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
                    transcript_path,
                    ..Default::default()
                },
                None => AgentResult {
                    ok: false,
                    data: data.map(Value::Object),
                    text,
                    duration_s: duration,
                    error: Some(format!("command exit {code}: {}", py::tail(&stderr, 2000))),
                    transcript_path,
                    ..Default::default()
                },
            };
        }
        let Some(data) = data else {
            let tail = if stderr.is_empty() {
                py::tail(&stdout, 2000)
            } else {
                py::tail(&stderr, 2000)
            };
            return AgentResult {
                ok: false,
                error: Some(format!("no JSON object in command output: {tail}")),
                duration_s: duration,
                transcript_path,
                ..Default::default()
            };
        };
        AgentResult {
            ok: true,
            data: Some(Value::Object(data)),
            text: stdout.trim().to_string(),
            duration_s: duration,
            transcript_path,
            model: call.model.clone().or_else(|| self.cfg.model.clone()),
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
            return failed(format!("could not make the folder: {e}"));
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
            let _ = fs::write(&transcript, "");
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

/// The last top-level {...} that parses as JSON. Objects nested inside another object are skipped.
fn last_json_object(text: &str) -> Option<Map<String, Value>> {
    let mut found = None;
    let mut pos = 0;
    while let Some(offset) = text[pos..].find('{') {
        let start = pos + offset;
        let mut stream = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(Value::Object(object))) => {
                found = Some(object);
                pos = start + stream.byte_offset();
            }
            _ => pos = start + 1,
        }
    }
    found
}

/// Reads a stream to its end on a thread, keeping only its last part. The text arrives on the channel.
fn collect_output<R: Read + Send + 'static>(mut pipe: R) -> io::Result<Receiver<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    kept.extend_from_slice(&chunk[..n]);
                    if kept.len() > 2 * KEEP_OUTPUT {
                        kept.drain(..kept.len() - KEEP_OUTPUT);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if kept.len() > KEEP_OUTPUT {
            kept.drain(..kept.len() - KEEP_OUTPUT);
        }
        let _ = tx.send(kept);
    })?;
    Ok(rx)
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

/// Kills the command's whole process group (the command was started as a group leader), like Python's os.killpg.
fn kill_group(child: &mut Child) {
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
