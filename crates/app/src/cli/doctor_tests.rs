//! Tests for doctor.rs (DESIGN.md §8.3). No network. Each computer is a folder of the test's own with fake programs in it; its
//! lab Python is a fake that has no lab package, so the checks never depend on what this machine has installed.

use super::*;
use super::super::testkit::{fake_computer, with_console};
use crate::factory::Factory;
use factory_agents::machine::Machine;
use factory_guard::{GB, Guard};
use std::path::Path;
use std::sync::Arc;

/// A computer in `dir` with the `programs` and a lab Python that has no lab package.
fn computer(dir: &Path, programs: &[(&str, &str)], env: &[(&str, &str)]) -> Arc<Machine> {
    let lab = dir.join("bin/lab-python").to_string_lossy().into_owned();
    let mut programs = programs.to_vec();
    programs.push(("lab-python", "echo '{\"numpy\": null, \"scipy\": null, \"torch\": null}'"));
    let mut env = env.to_vec();
    env.push(("FACTORY_PYTHON", lab.as_str()));
    fake_computer(dir, &programs, &env)
}

/// A factory of its own in `dir`, on `machine`.
fn factory_on(dir: &Path, machine: &Arc<Machine>) -> Factory {
    Factory::open(&dir.join("runs"), None, machine.clone(), Guard::off()).unwrap()
}

/// What `doctor` prints on this factory's computer.
fn doctor_says(f: &Factory, ping: bool) -> Vec<String> {
    let (result, out, _) = with_console(&f.machine, |con| doctor(ping, f, con));
    assert!(result.unwrap());
    out.lines().map(str::to_string).collect()
}

#[test]
fn test_doctor_without_ping() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[], &[]);
    let out = doctor_says(&factory_on(dir.path(), &machine), false).join("\n");
    assert!(out.contains("programs:") && out.contains("pdks:"), "{out}");
    assert!(out.contains("P5"), "{out}");
}

#[test]
fn test_doctor_says_the_sandbox_is_available() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[("bwrap", "exit 0"), ("socat", "exit 0")], &[]);
    let lines = doctor_says(&factory_on(dir.path(), &machine), false);
    assert!(lines.iter().any(|l| l == "sandbox: available (bubblewrap and socat start)"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "sandbox setting: auto"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("sandbox:") && l.contains("missing")), "{lines:?}");
}

#[test]
fn test_doctor_says_the_sandbox_is_missing_and_how_to_install_it() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[("socat", "exit 0")], &[]);
    let lines = doctor_says(&factory_on(dir.path(), &machine), false);
    let want = "sandbox: missing. Live agents' shell commands are not isolated. Install with: ./run.sh setup --sandbox (or: sudo \
                apt install bubblewrap socat)";
    assert!(lines.iter().any(|l| l == want), "{lines:?}");
}

#[test]
fn test_doctor_says_when_the_sandbox_is_there_but_cannot_start() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[("bwrap", "exit 3"), ("socat", "exit 0")], &[]);
    let out = doctor_says(&factory_on(dir.path(), &machine), false).join("\n");
    assert!(out.contains("sandbox: found, but bubblewrap can't start here"), "{out}");
}

#[test]
fn test_doctor_prints_the_current_sandbox_setting() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[], &[]);
    let f = factory_on(dir.path(), &machine);
    let mut settings = f.engine.settings();
    settings.sandbox = "off".into();
    f.engine.update_settings(&settings).unwrap();
    let lines = doctor_says(&f, false);
    assert!(lines.iter().any(|l| l == "sandbox setting: off"), "{lines:?}");
}

#[test]
fn test_doctor_lists_the_live_checks_with_fixes() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[], &[]);
    let lines = doctor_says(&factory_on(dir.path(), &machine), false);
    let at = lines.iter().position(|l| l == "Ready for live orders:").expect("the live checks");
    let rest = &lines[at + 1..];
    assert!(rest.iter().any(|l| l.trim_start().starts_with("NO  Lab Python")), "{rest:?}");
    assert!(rest.iter().any(|l| l.contains("fix: ./run.sh setup --lab")), "{rest:?}");
}

#[test]
fn test_doctor_prints_the_memory_line_of_this_computer() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[], &[]);
    let lines = doctor_says(&factory_on(dir.path(), &machine), false);
    assert!(lines.iter().any(|l| l.starts_with("memory: this computer has ")), "{lines:?}");
}

#[test]
fn test_the_memory_lines_give_the_limits_worked_out_from_the_computer() {
    let limits = Limits::work_out(16 * GB, 0.0, 0.0);
    let lines = memory_text(16 * GB, limits, "Linux version 5.15.0-generic (gcc)");
    assert_eq!(lines, ["memory: this computer has 16.0 GB. All agents together may use 12.8 GB, and each agent 6.4 GB."]);
    let limits = Limits::work_out(16 * GB, 4.0, 2.0);
    let lines = memory_text(16 * GB, limits, "");
    assert_eq!(lines, ["memory: this computer has 16.0 GB. All agents together may use 4.0 GB, and each agent 2.0 GB."]);
}

#[test]
fn test_under_windows_the_memory_lines_say_where_the_limit_comes_from() {
    let limits = Limits::work_out(16 * GB, 0.0, 0.0);
    for version in ["Linux version 5.15.167.4-microsoft-standard-WSL2", "Linux version 6.6.0 (MICROSOFT)"] {
        let lines = memory_text(16 * GB, limits, version);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].starts_with("  This is Linux inside Windows. Windows gives it half of the computer's memory"), "{lines:?}");
        assert!(lines[1].ends_with("unless a file named .wslconfig in your Windows user folder says otherwise."), "{lines:?}");
    }
}

#[test]
fn test_ping_says_what_claude_answered() {
    let dir = tempfile::tempdir().unwrap();
    let pc = dir.path().join("pc");
    let claude = pc.join("bin/claude-fake");
    let machine = computer(&pc, &[("claude-fake", "echo OK")], &[("CLAUDE_CODE_BIN", claude.to_str().unwrap())]);
    let out = doctor_says(&factory_on(dir.path(), &machine), true).join("\n");
    assert!(out.contains("claude -p answered (exit 0): OK"), "{out}");
}

#[test]
fn test_ping_says_when_claude_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let machine = computer(&dir.path().join("pc"), &[], &[("CLAUDE_CODE_BIN", "/nonexistent/claude-for-a-test")]);
    let out = doctor_says(&factory_on(dir.path(), &machine), true).join("\n");
    assert!(out.contains("claude -p did not answer:"), "{out}");
}

#[test]
fn test_ping_does_not_wait_for_a_program_that_prints_a_lot() {
    let dir = tempfile::tempdir().unwrap();
    let pc = dir.path().join("pc");
    let claude = pc.join("bin/claude-loud");
    let body = "yes | head -c 3000000; echo; echo OK";
    let machine = computer(&pc, &[("claude-loud", body)], &[("CLAUDE_CODE_BIN", claude.to_str().unwrap())]);
    let out = doctor_says(&factory_on(dir.path(), &machine), true).join("\n");
    assert!(out.contains("claude -p answered (exit 0): y"), "{out}");
}
