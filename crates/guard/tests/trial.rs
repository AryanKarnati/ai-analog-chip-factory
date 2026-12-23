//! The guard against real programs. The trial program runs inside a place of its own (a systemd scope made by
//! `place::settle`) and does what the test asks; the watch actions run without control groups. Every program the
//! trial starts stays under 400 MB, and every job under 200 MB.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

fn trial_path() -> PathBuf {
    // The test program is target/debug/deps/<name>; the examples are target/debug/examples/.
    let exe = std::env::current_exe().expect("the test knows its own path");
    let path = exe.parent().and_then(|p| p.parent()).expect("target/debug").join("examples").join("trial");
    assert!(path.exists(), "build the example first: cargo build -p factory-guard --example trial");
    path
}

fn run_trial(action: &str) -> Value {
    run_trial_with(action, &[])
}

fn run_trial_with(action: &str, env: &[(&str, &str)]) -> Value {
    let mut command = Command::new(trial_path());
    command.arg(action);
    for (key, value) in env {
        command.env(key, value);
    }
    let out = command.output().expect("the trial program starts");
    assert!(out.status.success(), "trial {action} failed: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = stdout.lines().last().unwrap_or_default();
    serde_json::from_str(line).unwrap_or_else(|err| panic!("trial {action} printed no JSON ({err}): {stdout}"))
}

/// True when this machine lets a program start in a systemd scope of its own.
fn systemd_scope_works() -> bool {
    Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .status()
        .is_ok_and(|s| s.success())
}

/// Says loudly that a control group test cannot run here, and returns false.
fn can_run_groups(test: &str) -> bool {
    if systemd_scope_works() {
        return true;
    }
    eprintln!("NOT RUN: {test}: systemd-run --user does not work here, so the control group test is skipped");
    false
}

#[test]
fn a_program_over_the_job_limit_is_stopped_and_the_rest_goes_on() {
    if !can_run_groups("a_program_over_the_job_limit_is_stopped_and_the_rest_goes_on") {
        return;
    }
    let v = run_trial("agent");
    assert_eq!(v["mode"], "limits");
    assert_eq!(v["report"]["group"], true);
    assert_eq!(v["report"]["kills"], 1);
    let out = v["report"]["output"].as_str().unwrap_or_default();
    assert!(out.contains("python ended with 137"), "the program was not killed: {out}");
    assert!(out.contains("shell goes on"), "the shell of the job did not go on: {out}");
    assert!(!out.contains("all 400 MB"));
    assert_eq!(v["status"]["last_stopped"]["label"], "trace-ops", "the dashboard names the last stop");
}

#[test]
fn two_jobs_that_do_not_fit_together_run_one_after_the_other() {
    if !can_run_groups("two_jobs_that_do_not_fit_together_run_one_after_the_other") {
        return;
    }
    let v = run_trial("two");
    assert_eq!(v["report"]["early"], 0, "a short wait is not worth a line");
    assert_eq!(v["report"]["waited"], json!(["second-job waits for free memory. It starts by itself."]));
    assert_eq!(v["report"]["first"], "done");
    assert_eq!(v["report"]["second"], "second-ran");
}

#[test]
fn programs_left_behind_by_a_job_are_gone_after_its_drop() {
    if !can_run_groups("programs_left_behind_by_a_job_are_gone_after_its_drop") {
        return;
    }
    let v = run_trial("cleanup");
    let r = &v["report"];
    assert_eq!(r["pids"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["alive_after_drop"], json!([]), "a program stayed behind: {r}");
    assert_eq!(r["group_exists"], false, "the job's folder is still there: {r}");
    assert_eq!(r["mark_lines"], 0, "FACTORY_OWN_PLACE reached the job: {r}");
}

#[test]
fn a_job_runs_with_oom_score_500_and_without_the_session_bus() {
    if !can_run_groups("a_job_runs_with_oom_score_500_and_without_the_session_bus") {
        return;
    }
    let v = run_trial_with("adjusted", &[("XDG_RUNTIME_DIR", "/run/user/1000"), ("DBUS_SESSION_BUS_ADDRESS", "x")]);
    check_adjusted(&v);
}

#[test]
fn a_job_runs_with_oom_score_500_without_control_groups() {
    let v = run_trial_with("watch-adjusted", &[("XDG_RUNTIME_DIR", "/run/user/1000")]);
    check_adjusted(&v);
}

fn check_adjusted(v: &Value) {
    let out = v["report"]["output"].as_str().unwrap_or_default();
    assert!(out.contains("oom=500"), "the oom score is not 500: {out}");
    assert!(out.contains("xdg=none"), "the runtime directory reached the job: {out}");
    assert!(out.contains("bus=none"), "the session bus reached the job: {out}");
    let mark = v["report"]["mark"].as_str().unwrap_or_default();
    assert!(out.contains(&format!("tag={mark}-")), "the job's programs carry no tag: {out}");
}

#[test]
fn a_program_that_left_the_tree_by_a_double_fork_stays_in_the_job() {
    let v = run_trial("watch-double");
    let r = &v["report"];
    assert_eq!(r["alive_after_drop"], false, "a double fork stayed behind: {r}");
}

#[test]
fn stop_all_stops_every_program_of_the_running_jobs() {
    if can_run_groups("stop_all_stops_every_program_of_the_running_jobs") {
        let v = run_trial("stop-all");
        assert_eq!(v["report"]["alive_after_stop_all"], false, "{v}");
    }
    let v = run_trial("watch-stop-all");
    assert_eq!(v["report"]["alive_after_stop_all"], false, "{v}");
}

#[test]
fn a_nested_group_is_stopped_and_removed_with_its_job() {
    if !can_run_groups("a_nested_group_is_stopped_and_removed_with_its_job") {
        return;
    }
    let v = run_trial("nested");
    let r = &v["report"];
    assert_eq!(r["moved"], true, "the program did not move into its group: {r}");
    assert_eq!(r["alive_after_drop"], false, "{r}");
    assert_eq!(r["nested_gone"], true, "{r}");
    assert_eq!(r["group_gone"], true, "{r}");
}

#[test]
fn what_an_earlier_factory_left_running_is_stopped_when_its_note_says_cut_off() {
    if can_run_groups("what_an_earlier_factory_left_running_is_stopped_when_its_note_says_cut_off") {
        let v = run_trial("left-over");
        let r = &v["report"];
        assert!(r["last"].as_str().unwrap_or_default().starts_with("CutOff"), "{r}");
        // The note's scope is this process's own scope, and its server group still holds this process: a scope with a
        // live process is not killed, so the program stays until the job ends.
        assert_eq!(r["gone_after_take"], false, "a left over group of a scope with a live process was killed: {r}");
    }
    let v = run_trial("watch-left-over");
    let r = &v["report"];
    assert!(r["last"].as_str().unwrap_or_default().starts_with("CutOff"), "{r}");
    assert_eq!(r["gone_after_take"], true, "the left over program stayed: {r}");
}

#[test]
fn watch_stops_a_program_over_the_job_limit_without_control_groups() {
    let v = run_trial("watch-agent");
    assert_eq!(v["mode"], "watching");
    assert_eq!(v["report"]["group"], false);
    assert_eq!(v["report"]["kills"], 1);
    let out = v["report"]["output"].as_str().unwrap_or_default();
    assert!(out.contains("python ended with 137"), "the program was not killed: {out}");
    assert!(out.contains("shell goes on"), "the shell of the job did not go on: {out}");
    assert_eq!(v["status"]["last_stopped"]["label"], "trace-ops", "the dashboard names the last stop");
}

#[test]
fn watch_leaves_nothing_behind_after_the_drop_without_control_groups() {
    let v = run_trial("watch-cleanup");
    let r = &v["report"];
    assert_eq!(r["alive_after_drop"], json!([]), "a program stayed behind: {r}");
    assert_eq!(r["mark_lines"], 0, "FACTORY_OWN_PLACE reached the job: {r}");
}
