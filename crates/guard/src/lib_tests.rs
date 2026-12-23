use super::*;
use crate::queue::{Meminfo, Probe};
use std::ffi::OsStr;

fn plenty() -> Probe {
    Arc::new(|| Some(Meminfo { total: 8 * GB, available: 6 * GB }))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn test_work_out_7_62_gb_gives_6_1_and_3_05() {
    let computer = (7.62 * GB as f64) as u64;
    let limits = Limits::work_out(computer, 0.0, 0.0);
    assert!(close(limits.total as f64 / GB as f64, 6.096), "total {}", limits.total);
    assert!(close(limits.per_job as f64 / GB as f64, 3.048), "per_job {}", limits.per_job);
    assert_eq!(gb(limits.total), 6.1);
}

#[test]
fn test_work_out_small_computer() {
    let limits = Limits::work_out(2 * GB, 0.0, 0.0);
    assert_eq!(limits.total, GB / 2);
    assert_eq!(limits.per_job, GB / 2);
}

#[test]
fn test_work_out_large_computer() {
    let limits = Limits::work_out(64 * GB, 0.0, 0.0);
    assert_eq!(limits.total, 64 * GB - (64 * GB / 5));
    assert_eq!(limits.per_job, 8 * GB);
}

#[test]
fn test_work_out_settings_larger_than_computer() {
    let computer = (7.62 * GB as f64) as u64;
    let limits = Limits::work_out(computer, 100.0, 100.0);
    assert_eq!(limits.total, computer - GB);
    assert_eq!(limits.per_job, limits.total);
    let limits = Limits::work_out(computer, 2.0, 0.0);
    assert_eq!(limits.total, 2 * GB);
    assert!(limits.per_job <= limits.total);
}

#[test]
fn test_off_guard_only_removes_the_mark_from_the_environment() {
    let guard = Guard::off();
    let job = guard.start(Kind::Agent, "dry", None, None).expect("the dry run never waits");
    let mut command = Command::new("true");
    command.env(place::MARK, "1");
    job.enter(&mut command);
    let removed = command
        .get_envs()
        .any(|(key, value)| key == OsStr::new(place::MARK) && value.is_none());
    assert!(removed);
    assert_eq!(job.memory_kills(), 0);
    assert_eq!(job.limit(), 0);
    let status = guard.status();
    assert_eq!(status["mode"], "off");
    assert_eq!(status["running"].as_array().map(Vec::len), Some(0));
}

#[test]
fn test_status_has_the_keys_of_the_design() {
    let limits = Limits { total: 900 * MB, per_job: 512 * MB };
    let guard = guard_with_probe(limits, plenty());
    let job = guard.start(Kind::Agent, "trace-ops", None, None).expect("job starts");
    let status = guard.status();
    for key in [
        "mode", "total_gb", "per_agent_gb", "used_gb", "computer_gb", "free_gb", "running", "waiting", "stopped",
        "last_stopped",
    ] {
        assert!(status.get(key).is_some(), "missing {key}");
    }
    assert_eq!(status["mode"], "watching");
    assert_eq!(status["total_gb"], 0.9);
    assert_eq!(status["running"][0]["label"], "trace-ops");
    assert_eq!(status["running"][0]["kind"], "agent");
    assert!(status["last_stopped"].is_null());
    drop(job);
}

#[test]
fn test_total_is_never_under_512_mb_and_per_job_never_under_256_mb() {
    let small = Limits::work_out(GB, 0.0, 0.0);
    assert_eq!(small.total, 512 * MB);
    let tiny = Limits::work_out(300 * MB, 0.0, 0.0);
    assert_eq!(tiny.total, 300 * MB, "never more than the computer has");
    let floor = Limits::work_out(4 * GB, 0.0, 0.01);
    assert_eq!(floor.per_job, 256 * MB);
    assert!(floor.per_job <= floor.total);
}
