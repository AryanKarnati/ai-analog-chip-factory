//! `doctor`: what this computer has and lacks, the sandbox, the memory, the P5 rule and what a live order needs.

use super::Console;
use super::serve::gb;
use crate::factory::Factory;
use factory_core::py;
use factory_core::{Result, presets};
use factory_guard::queue;
use factory_guard::Limits;
use std::fs;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long `claude -p` may take to answer the --ping.
const PING_LIMIT: Duration = Duration::from_secs(120);

pub fn doctor(ping: bool, f: &Factory, con: &mut Console) -> Result<bool> {
    let machine = f.machine.clone();
    let health = machine.health();
    for (group, items) in health.as_object().into_iter().flatten() {
        if group == "sandbox" {
            continue;
        }
        con.say(format!("{group}:"));
        for (name, path) in items.as_object().into_iter().flatten() {
            let mark = if py::truthy(path) { "found  " } else { "missing" };
            con.say(format!("  {mark} {name:<16} {}", path.as_str().unwrap_or_default()));
        }
    }
    if machine.sandbox_available() {
        con.say("sandbox: available (bubblewrap and socat start)");
    } else if machine.which("bwrap").is_some() && machine.which("socat").is_some() {
        con.say("sandbox: found, but bubblewrap can't start here. Live agents' shell commands are not isolated.");
    } else {
        con.say("sandbox: missing. Live agents' shell commands are not isolated. Install with: ./run.sh setup --sandbox (or: sudo \
                 apt install bubblewrap socat)");
    }
    let s = f.engine.settings();
    con.say(format!("sandbox setting: {}", s.sandbox));
    if let Some(total) = queue::system_memory_probe()().map(|m| m.total) {
        let limits = Limits::work_out(total, s.memory_limit_gb, s.agent_memory_gb);
        let proc_version = fs::read_to_string("/proc/version").unwrap_or_default();
        for line in memory_text(total, limits, &proc_version) {
            con.say(line);
        }
    }
    let verdict = if s.p5_ok() { "ok" } else { "NOT OK" };
    con.say("P5 (the checker is from another model family than the maker):");
    con.say(format!("  {verdict}: maker family {}, checker family {}", py::repr_str(&s.maker.family),
                    py::repr_str(&s.checker.family)));
    con.say("Ready for live orders:");
    let live = presets::settings_preset("live").unwrap_or_default();
    for item in machine.preflight(&live, None) {
        let ok = py::truthy(&item["ok"]);
        let name = item["name"].as_str().unwrap_or_default();
        con.say(format!("  {} {name}: {}", if ok { "ok " } else { "NO " }, item["why"].as_str().unwrap_or_default()));
        if !ok {
            con.say(format!("       fix: {}", item["fix"].as_str().unwrap_or_default()));
        }
    }
    if ping {
        let claude = machine.env.get("CLAUDE_CODE_BIN").filter(|c| !c.is_empty()).map_or("claude", String::as_str);
        con.say(ping_line(claude));
    }
    Ok(true)
}

/// The memory lines: this computer's memory, what all agents may use together and what each may use. Under Windows
/// (Linux inside WSL) one more line says where the limit of the computer comes from.
fn memory_text(computer: u64, limits: Limits, proc_version: &str) -> Vec<String> {
    let mut lines = vec![format!(
        "memory: this computer has {:.1} GB. All agents together may use {:.1} GB, and each agent {:.1} GB.",
        gb(computer),
        gb(limits.total),
        gb(limits.per_job)
    )];
    if proc_version.to_lowercase().contains("microsoft") {
        lines.push("  This is Linux inside Windows. Windows gives it half of the computer's memory unless a file named .wslconfig \
                    in your Windows user folder says otherwise."
            .into());
    }
    lines
}

/// The line that says whether `claude -p` answers, and what it answered.
fn ping_line(claude: &str) -> String {
    match ask(claude) {
        Ok((code, stdout, stderr)) => {
            let text = if stdout.is_empty() { stderr } else { stdout };
            let answer = text.trim().lines().next().unwrap_or("nothing");
            format!("claude -p answered (exit {code}): {answer}")
        }
        Err(e) => format!("claude -p did not answer: {e}"),
    }
}

/// Runs `claude -p` with one tiny question: its exit code, its output and its errors. Stopped after PING_LIMIT.
fn ask(claude: &str) -> io::Result<(i32, String, String)> {
    let mut child = Command::new(claude)
        .args(["-p", "Reply with the single word OK."])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = Instant::now() + PING_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let text = format!("Command '{claude} -p' timed out after {} seconds", PING_LIMIT.as_secs());
            return Err(io::Error::new(io::ErrorKind::TimedOut, text));
        }
        thread::sleep(Duration::from_millis(50));
    };
    Ok((status.code().unwrap_or(-1), out.join().unwrap_or_default(), err.join().unwrap_or_default()))
}

/// Reads a program's pipe on a thread of its own, so that a program that prints a lot never waits for us.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;
