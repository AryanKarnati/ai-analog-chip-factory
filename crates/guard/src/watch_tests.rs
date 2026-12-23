use super::*;
use crate::queue::{Meminfo, Probe};
use crate::{guard_with_probe, Kind, Limits, GB, MB};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A python3 program that holds `mb` megabytes and waits.
fn holding(mb: u64) -> Command {
    let mut command = Command::new("python3");
    command.arg("-c").arg(format!("import time; x = bytearray(b'x') * ({mb} << 20); time.sleep(60)"));
    command
}

/// Waits up to 5 seconds for the child to end. Some(signal) when it ended by a signal.
fn ended_by_signal(child: &mut Child) -> Option<i32> {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < until {
        if let Ok(Some(status)) = child.try_wait() {
            return status.signal();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn still_running(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(None))
}

#[test]
fn test_low_memory_stops_largest_program_of_largest_job_after_two_looks() {
    let low = Arc::new(AtomicBool::new(false));
    let low_in_probe = low.clone();
    let probe: Probe = Arc::new(move || {
        let available = if low_in_probe.load(Ordering::SeqCst) { 100 * MB } else { 6 * GB };
        Some(Meminfo { total: 8 * GB, available })
    });
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, probe);
    let job_a = guard.start(Kind::Test, "big-job", None, None).expect("starts");
    let job_b = guard.start(Kind::Test, "small-job", None, None).expect("starts");

    let mut a_large = holding(60);
    job_a.enter(&mut a_large);
    let mut a_large = a_large.spawn().expect("spawns");
    let mut a_small = holding(20);
    job_a.enter(&mut a_small);
    let mut a_small = a_small.spawn().expect("spawns");
    let mut b_only = holding(10);
    job_b.enter(&mut b_only);
    let mut b_only = b_only.spawn().expect("spawns");
    let mut outside = holding(80).spawn().expect("spawns");
    std::thread::sleep(Duration::from_millis(1500));

    let mut watcher = Watcher::default();
    low.store(true, Ordering::SeqCst);
    watcher.tick(&guard.shared);
    assert!(still_running(&mut a_large), "one look is not enough");

    watcher.tick(&guard.shared);
    assert_eq!(ended_by_signal(&mut a_large), Some(libc::SIGKILL), "the largest program of the largest job stops");
    assert!(still_running(&mut a_small), "only the largest program stops");
    assert!(still_running(&mut b_only), "the other job is kept");
    assert!(still_running(&mut outside), "a program outside the jobs is never stopped");
    assert_eq!(job_a.memory_kills(), 1);
    assert_eq!(job_b.memory_kills(), 0);

    let _ = outside.kill();
    let _ = outside.wait();
    drop(job_a);
    drop(job_b);
    assert_eq!(ended_by_signal(&mut a_small), Some(libc::SIGKILL));
    assert_eq!(ended_by_signal(&mut b_only), Some(libc::SIGKILL));
}
