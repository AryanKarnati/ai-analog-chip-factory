//! The program the guard's integration tests run inside a place of its own. `trial <action>` does the action, prints
//! one line of JSON and exits. Actions starting with `watch-` run without control groups.
use factory_guard::crash::RunLock;
use factory_guard::{place, Guard, Job, Kind, Limits, Place, MB};
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// 400 MB in steps of 20 MB: a job limited to 200 MB stops it on the way.
const PY_STEPS: &str = "import time; b = []; \
[(b.append(bytearray(b'x') * (20 << 20)), time.sleep(0.05)) for i in range(20)]; print('all 400 MB')";
const PY_HOLD: &str = "import time; x = bytearray(b'x') * (150 << 20); time.sleep(0.5); print('done')";
/// A background sleep that the shell does not wait for, and the shell itself waiting for a long time.
const SLEEPS: &str = "sleep 300 >/dev/null 2>&1 & echo $!; sleep 300";
/// The same, with the environment cleared (the tag gone).
const SLEEPS_CLEARED: &str = "env -i sleep 300 >/dev/null 2>&1 & echo $!; sleep 300";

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

/// Starts a shell inside the job and reads the first line it prints (a pid). The shell keeps running.
fn spawn_in(job: &Job, script: &str) -> (Child, String) {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    job.enter(&mut command);
    let mut child = command.spawn().expect("the shell starts");
    let mut line = String::new();
    let stdout = child.stdout.take().expect("piped");
    BufReader::new(stdout).read_line(&mut line).expect("a line");
    (child, line.trim().to_string())
}

/// A process that still runs: it exists, and it is not a zombie.
fn is_alive(pid: &str) -> bool {
    let Ok(pid) = pid.parse::<i64>() else { return false };
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()) != Some("Z"),
        Err(_) => false,
    }
}

/// Waits up to two seconds for a process to end.
fn wait_gone(pid: &str) -> bool {
    for _ in 0..200 {
        if !is_alive(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

/// (a): a python program over the job's limit is stopped, its shell goes on.
fn agent_over_limit(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "trace-ops", None, None).expect("starts");
    let script = format!("python3 -c \"{PY_STEPS}\"; echo \"python ended with $?\"; echo \"shell goes on\"");
    let out = run_in(&job, &script);
    let kills = job.memory_kills();
    let group = job.group_dir().is_some();
    drop(job);
    json!({"output": out, "kills": kills, "group": group})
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
    // a wait of a moment says nothing; this one lasts longer than the three seconds after which it is said
    thread::sleep(Duration::from_millis(1500));
    let early = said.lock().unwrap().len();
    thread::sleep(Duration::from_millis(2000));
    let mut own = Command::new("python3");
    own.arg("-c").arg(PY_HOLD).stdout(Stdio::piped());
    first.enter(&mut own);
    let held = own.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    drop(first);
    let second = waiter.join().unwrap_or_default();
    let said = said.lock().unwrap().clone();
    json!({"first": held.trim(), "early": early, "waited": said, "second": second.trim()})
}

/// (c), (d), (e): programs left behind by a job, the job's folder, and the mark in its environment.
fn cleanup(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "cleanup", None, None).expect("starts");
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("sleep 300 >/dev/null 2>&1 & echo $!; setsid sleep 301 >/dev/null 2>&1 & echo $!; \
              sleep 2; env | grep -c FACTORY_OWN_PLACE; true")
        .env(place::MARK, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    job.enter(&mut command);
    let out = command.output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let lines: Vec<&str> = out.lines().collect();
    let pids: Vec<String> = lines.iter().map(|l| l.trim().to_string()).filter(|l| l.parse::<i64>().is_ok()).take(2).collect();
    let group = job.group_dir();
    let mark_lines = lines.last().and_then(|l| l.trim().parse::<i64>().ok()).unwrap_or(-1);
    drop(job);
    let group_exists = group.as_ref().is_some_and(|g| g.exists());
    let alive: Vec<String> = pids.iter().filter(|p| is_alive(p)).cloned().collect();
    json!({"pids": pids, "alive_after_drop": alive, "group_exists": group_exists, "mark_lines": mark_lines})
}

/// The job's programs: oom score 500, no runtime directory and no session bus, and the tag of the job.
fn adjusted(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "adjusted", None, None).expect("starts");
    let out = run_in(
        &job,
        "echo oom=$(cat /proc/self/oom_score_adj); echo xdg=${XDG_RUNTIME_DIR:-none}; \
         echo bus=${DBUS_SESSION_BUS_ADDRESS:-none}; echo tag=${FACTORY_JOB:-none}",
    );
    drop(job);
    json!({"output": out, "mark": guard.mark()})
}

/// A double fork, left behind by a job: its program is found by the tag, also after its parent ended.
fn double_fork(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "double-fork", None, None).expect("starts");
    let pid = run_in(&job, "(setsid sleep 300 >/dev/null 2>&1 & echo $!)").trim().to_string();
    drop(job);
    json!({"pid": pid, "alive_after_drop": is_alive(&pid)})
}

/// Guard::stop_all: every program of every running job stops at once.
fn stop_everything(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "stop-all", None, None).expect("starts");
    let (mut child, pid) = spawn_in(&job, SLEEPS);
    guard.stop_all();
    let _ = child.wait();
    let alive = is_alive(&pid);
    drop(job);
    json!({"pid": pid, "alive_after_stop_all": alive})
}

/// Nested groups (control groups only): a program makes a group inside its job's group and moves itself there.
fn nested(guard: &Arc<Guard>) -> Value {
    let job = guard.start(Kind::Agent, "nested", None, None).expect("starts");
    let Some(group) = job.group_dir() else { return json!({"error": "the job has no group"}) };
    let inner = group.join("nested");
    let script = format!("mkdir {0} && echo $$ > {0}/cgroup.procs && ({SLEEPS_INNER})", inner.display());
    let (mut child, pid) = spawn_in(&job, &script);
    let moved = std::fs::read_to_string(inner.join("cgroup.procs")).map(|t| !t.trim().is_empty()).unwrap_or(false);
    drop(job);
    let _ = child.wait();
    json!({"moved": moved, "pid": pid, "alive_after_drop": is_alive(&pid),
           "nested_gone": !inner.exists(), "group_gone": !group.exists()})
}

const SLEEPS_INNER: &str = "sleep 300 >/dev/null 2>&1 & echo $!; sleep 300";

/// What an earlier factory left: its note says it was cut off, and this factory's lock stops what it left running.
fn left_over(guard: &Arc<Guard>, place: Place, cleared: bool) -> Value {
    let job = guard.start(Kind::Agent, "left-over", None, None).expect("starts");
    // With `cleared`, the program has no tag: only the job's control group can find it.
    let script = if cleared { SLEEPS_CLEARED } else { SLEEPS };
    let (mut child, pid) = spawn_in(&job, script);
    let jobs = job.group_dir().and_then(|g| g.parent().map(|p| p.display().to_string()));
    let dir = tempfile::tempdir().expect("a folder");
    // The tag stays out of the note then: a program just started carries it for a moment, and would be stopped for it.
    let mark = if cleared { String::new() } else { guard.mark() };
    let note = json!({"pid": 999_999_999, "address": "http://left", "started_at": 1.0, "seen_at": 1.0, "clean": false,
                      "jobs": jobs, "mark": mark});
    std::fs::write(dir.path().join("factory.lock"), note.to_string()).expect("the note");
    let cut_off = match RunLock::take(dir.path(), "http://new", &place) {
        Ok((lock, last)) => {
            drop(lock);
            format!("{last:?}")
        }
        Err(err) => format!("error {}", err.kind()),
    };
    let gone = wait_gone(&pid);
    drop(job);
    let _ = child.wait();
    json!({"last": cut_off, "pid": pid, "gone_after_take": gone, "jobs": jobs})
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let action = args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
    let (place, note) = if action.starts_with("watch-") {
        (Place::Watch, None)
    } else {
        place::settle(&args)
    };
    let guard = Guard::new(limits(), place.clone());
    let mode = guard.status()["mode"].clone();
    let name = action.trim_start_matches("watch-");
    let report = match name {
        "agent" => agent_over_limit(&guard),
        "two" => two_jobs(&guard),
        "cleanup" => cleanup(&guard),
        "adjusted" => adjusted(&guard),
        "double" => double_fork(&guard),
        "stop-all" => stop_everything(&guard),
        "nested" => nested(&guard),
        "left-over" => left_over(&guard, place, !action.starts_with("watch-")),
        other => json!({"error": format!("no action {other}")}),
    };
    let mut out = json!({"action": action, "mode": mode, "report": report, "status": guard.status()});
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    println!("{out}");
}
