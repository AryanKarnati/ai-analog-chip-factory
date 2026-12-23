use super::*;
use crate::queue::{Meminfo, Probe};
use std::ffi::OsStr;
use std::fs;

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

/// A thread that sets a cancel after `after`, so that a job waiting in the line gives up.
fn cancel_after(after: Duration) -> Arc<Signal> {
    let cancel = Arc::new(Signal::new());
    let later = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(after);
        later.set();
    });
    cancel
}

#[test]
fn test_two_jobs_that_exactly_fill_the_total_both_start() {
    let guard = guard_with_probe(Limits { total: GB, per_job: GB }, calm_probe());
    let _first = guard.start(Kind::Test, "one", None, None).expect("starts");
    let cancel = cancel_after(Duration::from_millis(300));
    let second = guard.start(Kind::Test, "two", Some(&cancel), None);
    assert!(second.is_some(), "512 MB and 512 MB is exactly the total: the second job fits");
}

#[test]
fn test_a_job_waits_while_the_free_memory_is_under_the_floor_plus_half_a_share() {
    // The floor of 8 GB is about 343 MB; a 1 GB share needs half of it more: 855 MB. 443 MB is not enough.
    let probe: Probe = Arc::new(|| Some(Meminfo { total: 8 * GB, available: 443 * MB }));
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, probe);
    let _first = guard.start(Kind::Test, "one", None, None).expect("starts");
    let cancel = cancel_after(Duration::from_millis(300));
    let second = guard.start(Kind::Test, "two", Some(&cancel), None);
    assert!(second.is_none(), "the second job waits for memory and is cancelled");
}

#[test]
fn test_a_new_job_does_not_jump_the_line() {
    let guard = guard_with_probe(Limits { total: 3 * GB / 2, per_job: 2 * GB }, calm_probe());
    let first = guard.start(Kind::Test, "first", None, None).expect("starts");
    let line = guard.clone();
    let queued = std::thread::spawn(move || line.start(Kind::Test, "second", None, None).is_some());
    std::thread::sleep(Duration::from_millis(300));
    // A 512 MB seat would fit beside the first job, but the second one is first in the line.
    let cancel = cancel_after(Duration::from_millis(300));
    let third = guard.start(Kind::Seat, "third", Some(&cancel), None);
    assert!(third.is_none(), "the third job waits behind the second");
    drop(first);
    assert!(queued.join().unwrap(), "the second job starts once the first has ended");
}

#[test]
fn test_the_kills_of_a_finished_job_stay_in_the_count() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 256 * MB }, calm_probe());
    let job = guard.start(Kind::Test, "big", None, None).expect("starts");
    let mut program = Command::new("python3");
    program.arg("-c").arg("import time\nx = bytearray(b'x') * (300 << 20)\ntime.sleep(6)");
    job.enter(&mut program);
    let mut child = program.spawn().expect("python starts");
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while job.memory_kills() == 0 && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
        crate::watch::Watcher::default().tick(&guard.shared);
    }
    let _ = child.kill();
    let _ = child.wait();
    drop(job);
    assert_eq!(guard.status()["stopped"].as_u64(), Some(1), "the stop of the finished job is still counted");
}

#[test]
fn test_set_limits_writes_the_total_of_the_jobs_folder() {
    let jobs = tempfile::tempdir().unwrap();
    let guard = crate::guard_with_groups(Limits { total: 4 * GB, per_job: 2 * GB }, jobs.path().to_path_buf(), calm_probe());
    guard.set_limits(Limits { total: 3 * GB, per_job: 2 * GB });
    assert_eq!(fs::read_to_string(jobs.path().join("memory.max")).unwrap(), (3 * GB).to_string());
}

#[test]
fn test_leaving_a_job_notes_a_stop_the_kernel_made() {
    let jobs = tempfile::tempdir().unwrap();
    let guard = crate::guard_with_groups(Limits { total: 4 * GB, per_job: 2 * GB }, jobs.path().to_path_buf(), calm_probe());
    let job = guard.start(Kind::Test, "kernel", None, None).expect("starts");
    let dir = job.rec.group.clone().expect("the job has a group");
    fs::write(dir.join("memory.events"), "oom 1\noom_kill 1\n").unwrap();
    drop(job);
    assert_eq!(guard.status()["last_stopped"]["label"], "kernel");
}

#[test]
fn test_a_job_whose_cancel_is_set_is_not_let_in_even_when_nothing_waits() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let cancel = Signal::new();
    cancel.set();
    assert!(guard.start(Kind::Test, "late", Some(&cancel), None).is_none());
    assert!(guard.shared.book.lock().running.is_empty());
}

#[test]
fn test_after_stop_all_no_job_is_let_in() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let _job = guard.start(Kind::Test, "before", None, None).expect("starts");
    guard.stop_all();
    assert!(guard.start(Kind::Test, "after", None, None).is_none());
}

#[test]
fn test_the_share_is_taken_from_the_limits_when_a_job_is_let_in() {
    let low = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = low.clone();
    let probe: Probe = Arc::new(move || {
        let available = if flag.load(std::sync::atomic::Ordering::SeqCst) { 100 * MB } else { 6 * GB };
        Some(Meminfo { total: 8 * GB, available })
    });
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: GB }, probe);
    let _first = guard.start(Kind::Test, "one", None, None).expect("starts");
    low.store(true, std::sync::atomic::Ordering::SeqCst);
    let line = guard.clone();
    let queued = std::thread::spawn(move || line.start(Kind::Test, "two", None, None));
    std::thread::sleep(Duration::from_millis(300));
    guard.set_limits(Limits { total: 4 * GB, per_job: 2 * GB });
    low.store(false, std::sync::atomic::Ordering::SeqCst);
    let second = queued.join().unwrap().expect("starts");
    assert_eq!(second.rec.share, GB, "the share is the one of the limits at the start: 1 GB");
}

#[test]
fn test_a_program_entered_before_stop_all_cannot_start() {
    let limits = Limits { total: 4 * GB, per_job: 2 * GB };
    let jobs = tempfile::tempdir().unwrap();
    let guards = [guard_with_probe(limits, calm_probe()), guard_with_groups(limits, jobs.path().to_path_buf(), calm_probe())];
    for guard in guards {
        let job = guard.start(Kind::Test, "entered", None, None).expect("starts");
        if let Some(dir) = job.group_dir() {
            // A plain file stands in for the job's cgroup.procs: joining it is a write, as on a real group.
            fs::write(dir.join("cgroup.procs"), "").unwrap();
        }
        let mut command = Command::new("sleep");
        command.arg("6");
        job.enter(&mut command);
        guard.stop_all();
        if let Ok(mut child) = command.spawn() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("a program entered before stop_all was started");
        }
    }
}
