use super::*;
use crate::queue::{Meminfo, Probe};
use crate::{guard_with_probe, Kind, Limits, GB, MB};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// A python3 program that holds `mb` megabytes and waits.
fn holding(mb: u64) -> Command {
    let mut command = Command::new("python3");
    command.arg("-c").arg(format!("import time; x = bytearray(b'x') * ({mb} << 20); time.sleep(60)"));
    command
}

/// A child that is killed when the test ends, also when an assertion fails before the end.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let mut a_large = KillOnDrop(a_large.spawn().expect("spawns"));
    let mut a_small = holding(20);
    job_a.enter(&mut a_small);
    let mut a_small = KillOnDrop(a_small.spawn().expect("spawns"));
    let mut b_only = holding(10);
    job_b.enter(&mut b_only);
    let mut b_only = KillOnDrop(b_only.spawn().expect("spawns"));
    let mut outside = KillOnDrop(holding(80).spawn().expect("spawns"));
    std::thread::sleep(Duration::from_millis(1500));

    let mut watcher = Watcher::default();
    low.store(true, Ordering::SeqCst);
    watcher.tick(&guard.shared);
    assert!(still_running(&mut a_large.0), "one look is not enough");

    watcher.tick(&guard.shared);
    assert_eq!(ended_by_signal(&mut a_large.0), Some(libc::SIGKILL), "the largest program of the largest job stops");
    assert!(still_running(&mut a_small.0), "only the largest program stops");
    assert!(still_running(&mut b_only.0), "the other job is kept");
    assert!(still_running(&mut outside.0), "a program outside the jobs is never stopped");
    assert_eq!(job_a.memory_kills(), 1);
    assert_eq!(job_b.memory_kills(), 0);
    let last = guard.status()["last_stopped"]["label"].clone();
    assert_eq!(last, "big-job", "the dashboard names the job of the last stop");

    drop(job_a);
    drop(job_b);
    assert_eq!(ended_by_signal(&mut a_small.0), Some(libc::SIGKILL));
    assert_eq!(ended_by_signal(&mut b_only.0), Some(libc::SIGKILL));
}

#[test]
fn test_memory_in_shared_mappings_is_counted_too() {
    let mut shared = Command::new("python3");
    shared.arg("-c").arg(
        "import mmap, time; m = mmap.mmap(-1, 60 << 20, flags=mmap.MAP_SHARED | mmap.MAP_ANONYMOUS); \
         m.write(b'x' * (60 << 20)); time.sleep(30)",
    );
    let child = KillOnDrop(shared.spawn().expect("spawns"));
    std::thread::sleep(Duration::from_millis(1500));
    let mem = memory_of_pid(child.0.id() as i32).expect("the process has a status");
    assert!(mem >= 50 * MB, "shared pages must count: {mem}");
}
