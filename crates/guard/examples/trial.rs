//! The program the guard's integration tests run inside a place of its own. `trial <action>` does the action, prints
//! one line of JSON and exits. Actions starting with `watch-` run without control groups.
use factory_guard::{place, Guard, Job, Kind, Limits, Place, MB};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const PY_STEPS: &str = "import time; b = []; \
[(b.append(bytearray(b'x') * (20 << 20)), time.sleep(0.05)) for i in range(20)]; print('all 400 MB')";
const PY_HOLD: &str = "import time; x = bytearray(b'x') * (150 << 20); time.sleep(0.5); print('done')";

fn limits() -> Limits {
    Limits { total: 300 * MB, per_job: 200 * MB }
}

/// Runs a shell command inside the job and returns its standard output.
fn run_in(job: &Job, script: &str) -> String {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    job.enter(&mut command);
    let output = command.output().expect("the shell starts");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// (a): a python program over the job's limit is stopped, its shell goes on.
fn agent_over_limit(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "trace-ops", None, None).expect("starts");
    let script = format!("python3 -c \"{PY_STEPS}\"; echo \"python ended with $?\"; echo \"shell goes on\"");
    let out = run_in(&job, &script);
    json!({"output": out, "kills": job.memory_kills(), "group": job.group_dir().is_some()})
}

/// (b): two jobs that do not fit together: the second waits, and starts when the first is gone.
fn two_jobs(guard: &Arc<Guard>) -> Value {
    let first = guard.start(Kind::Agent, "first-job", None, None).expect("starts");
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let (waiter_guard, waiter_said) = (guard.clone(), said.clone());
    let waiter = thread::spawn(move || {
        let say = |text: &str| waiter_said.lock().unwrap().push(text.to_string());
        let job = waiter_guard.start(Kind::Agent, "second-job", None, Some(&say)).expect("starts");
        run_in(&job, "echo second-ran")
    });
    thread::sleep(Duration::from_millis(300));
    let mut own = Command::new("python3");
    own.arg("-c").arg(PY_HOLD).stdout(Stdio::piped());
    first.enter(&mut own);
    let held = own.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    drop(first);
    let second = waiter.join().unwrap_or_default();
    let said = said.lock().unwrap().clone();
    json!({"first": held.trim(), "waited": said, "second": second.trim()})
}

/// (c), (d), (e): programs left behind by a job, the job's folder, and the mark in its environment.
fn cleanup(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "cleanup", None, None).expect("starts");
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(
            "sleep 300 >/dev/null 2>&1 & echo $!; setsid sleep 301 >/dev/null 2>&1 & echo $!; \
             sleep 2; env | grep -c FACTORY_OWN_PLACE; true",
        )
        .env(place::MARK, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    job.enter(&mut command);
    let out = command.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let lines: Vec<&str> = out.lines().collect();
    let pids: Vec<i64> = lines.iter().filter_map(|l| l.trim().parse().ok()).take(2).collect();
    let group = job.group_dir();
    let env_lines = lines.last().and_then(|l| l.trim().parse::<i64>().ok()).unwrap_or(-1);
    drop(job);
    let group_exists = group.as_ref().is_some_and(|g| g.exists());
    let alive: Vec<i64> = pids.iter().copied().filter(|pid| is_alive(*pid)).collect();
    json!({"pids": pids, "alive_after_drop": alive, "group_exists": group_exists, "mark_lines": env_lines})
}

/// A process that still runs: it exists, and it is not a zombie.
fn is_alive(pid: i64) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()) != Some("Z"),
        Err(_) => false,
    }
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
    let (place, note) = if action.starts_with("watch-") {
        (Place::Watch, None)
    } else {
        place::settle(&args)
    };
    let guard = Guard::new(limits(), place);
    let mode = guard.status()["mode"].clone();
    let report = match action.trim_start_matches("watch-") {
        "agent" => agent_over_limit(&guard),
        "two" => two_jobs(&guard),
        "cleanup" => cleanup(&guard),
        other => json!({"error": format!("no action {other}")}),
    };
    let mut out = json!({"action": action, "mode": mode, "report": report, "status": guard.status()});
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    println!("{out}");
}
