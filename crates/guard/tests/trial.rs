//! The guard against real programs. The trial program runs inside a place of its own (a systemd scope made by
//! `place::settle`) and does what the test asks; the watch actions run without control groups.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

fn trial_path() -> PathBuf {
    // The test program is target/debug/deps/<name>; the examples are target/debug/examples/.
    let exe = std::env::current_exe().expect("the test knows its own path");
    exe.parent().and_then(|p| p.parent()).expect("target/debug").join("examples").join("trial")
}

fn run_trial(action: &str) -> Value {
    let out = Command::new(trial_path()).arg(action).output().expect("the trial program starts");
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

#[test]
fn a_program_over_the_job_limit_is_stopped_and_the_rest_goes_on() {
    if !systemd_scope_works() {
        println!("systemd-run --user does not work here: the control group tests are skipped");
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
}

#[test]
fn two_jobs_that_do_not_fit_together_run_one_after_the_other() {
    if !systemd_scope_works() {
        println!("systemd-run --user does not work here: the control group tests are skipped");
        return;
    }
    let v = run_trial("two");
    assert_eq!(v["report"]["waited"], json!(["second-job waits for free memory. It starts by itself."]));
    assert_eq!(v["report"]["first"], "done");
    assert_eq!(v["report"]["second"], "second-ran");
}

#[test]
fn programs_left_behind_by_a_job_are_gone_after_its_drop() {
    if !systemd_scope_works() {
        println!("systemd-run --user does not work here: the control group tests are skipped");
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
fn watch_stops_a_program_over_the_job_limit_without_control_groups() {
    let v = run_trial("watch-agent");
    assert_eq!(v["mode"], "watching");
    assert_eq!(v["report"]["group"], false);
    assert_eq!(v["report"]["kills"], 1);
    let out = v["report"]["output"].as_str().unwrap_or_default();
    assert!(out.contains("python ended with 137"), "the program was not killed: {out}");
    assert!(out.contains("shell goes on"), "the shell of the job did not go on: {out}");
}

#[test]
fn watch_leaves_nothing_behind_after_the_drop_without_control_groups() {
    let v = run_trial("watch-cleanup");
    let r = &v["report"];
    assert_eq!(r["alive_after_drop"], json!([]), "a program stayed behind: {r}");
    assert_eq!(r["mark_lines"], 0, "FACTORY_OWN_PLACE reached the job: {r}");
}
