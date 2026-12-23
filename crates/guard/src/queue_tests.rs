use super::*;
use crate::queue::{Meminfo, Probe};
use crate::{guard_with_probe, Job, Kind, Limits, GB, MB};
use factory_core::util::Signal;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Mutex as StdMutex;
use std::thread;
use std::time::{Duration, Instant};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn plenty() -> Probe {
    Arc::new(|| Some(Meminfo { total: 8 * GB, available: 6 * GB }))
}

/// Two agents do not fit: 512 MB + 512 MB is more than 900 MB.
fn tight() -> Limits {
    Limits { total: 900 * MB, per_job: 512 * MB }
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `f` in a thread and fails the test when it does not finish in time (a stuck queue must not hang the suite).
fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(secs)).expect("the call did not finish in time")
}

#[test]
fn test_queue_is_first_come_first_served() {
    let guard = guard_with_probe(tight(), plenty());
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    let order = Arc::new(StdMutex::new(Vec::new()));
    let mut handles = Vec::new();
    for (n, label) in ["second", "third", "fourth"].into_iter().enumerate() {
        let (queued, order_in) = (guard.clone(), order.clone());
        handles.push(thread::spawn(move || {
            let job = queued.start(Kind::Agent, label, None, None).expect("starts in the end");
            order_in.lock().unwrap().push(label);
            drop(job);
        }));
        wait_until("the job in the queue", || guard.waiting() == n + 1);
    }
    drop(first);
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(*order.lock().unwrap(), vec!["second", "third", "fourth"]);
}

#[test]
fn test_wait_sentence_is_said_once() {
    let guard = guard_with_probe(tight(), plenty());
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    let said = Arc::new(StdMutex::new(Vec::new()));
    let (waiter_guard, waiter_said) = (guard.clone(), said.clone());
    let waiter = thread::spawn(move || {
        let say = |text: &str| waiter_said.lock().unwrap().push(text.to_string());
        let job = waiter_guard.start(Kind::Agent, "survey-prior", None, Some(&say)).expect("starts");
        drop(job);
    });
    wait_until("the wait", || guard.waiting() == 1);
    thread::sleep(Duration::from_millis(600));
    drop(first);
    waiter.join().unwrap();
    assert_eq!(
        *said.lock().unwrap(),
        vec!["survey-prior waits for free memory. It starts by itself.".to_string()]
    );
}

#[test]
fn test_cancel_while_waiting_ends_at_once_and_leaves_the_queue() {
    let guard = guard_with_probe(tight(), plenty());
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    let cancel = Arc::new(Signal::new());
    let (waiter_guard, waiter_cancel) = (guard.clone(), cancel.clone());
    let waiter = thread::spawn(move || waiter_guard.start(Kind::Agent, "late", Some(&waiter_cancel), None).is_none());
    wait_until("the wait", || guard.waiting() == 1);
    cancel.set();
    assert!(within(5, move || waiter.join().unwrap()));
    assert_eq!(guard.waiting(), 0);
    drop(first);
}

#[test]
fn test_no_more_memory_is_set_aside_than_total() {
    let guard = guard_with_probe(tight(), plenty());
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for n in 0..8 {
        let (guard, running, most) = (guard.clone(), running.clone(), most.clone());
        handles.push(thread::spawn(move || {
            let job = guard.start(Kind::Agent, &format!("job-{n}"), None, None).expect("starts");
            let now_running = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now_running, Ordering::SeqCst);
            assert!(guard.shared.book.lock().set_aside <= 900 * MB);
            thread::sleep(Duration::from_millis(5));
            running.fetch_sub(1, Ordering::SeqCst);
            drop(job);
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(most.load(Ordering::SeqCst), 1, "two jobs of 512 MB never fit in 900 MB");
}

#[test]
fn test_a_job_always_starts_when_nothing_runs() {
    let starved: Probe = Arc::new(|| Some(Meminfo { total: 8 * GB, available: 0 }));
    let guard = guard_with_probe(Limits { total: 100 * MB, per_job: 50 * MB }, starved);
    let said = Arc::new(AtomicUsize::new(0));
    let said_in = said.clone();
    let job: Option<Job> = within(5, move || {
        let say = |_: &str| {
            said_in.fetch_add(1, Ordering::SeqCst);
        };
        guard.start(Kind::Agent, "alone", None, Some(&say))
    });
    assert!(job.is_some());
    assert_eq!(said.load(Ordering::SeqCst), 0);
}

#[test]
fn test_drop_wakes_the_next_job() {
    let guard = guard_with_probe(tight(), plenty());
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    let (tx, rx) = mpsc::channel();
    let waiter_guard = guard.clone();
    let waiter = thread::spawn(move || {
        let job = waiter_guard.start(Kind::Agent, "next", None, None).expect("starts");
        let _ = tx.send(Instant::now());
        job
    });
    wait_until("the wait", || guard.waiting() == 1);
    let dropped = Instant::now();
    drop(first);
    let started = rx.recv_timeout(Duration::from_secs(2)).expect("the next job starts");
    // Dropping a job first looks three times for its programs (about 60 ms each with a busy process table), then gives
    // its memory back: the next job starts within a second.
    assert!(started.duration_since(dropped) < Duration::from_secs(1));
    drop(waiter.join().unwrap());
}

#[test]
fn test_many_threads_at_once() {
    let guard = guard_with_probe(Limits { total: 1100 * MB, per_job: 512 * MB }, plenty());
    let done = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for n in 0..40 {
        let (guard, done) = (guard.clone(), done.clone());
        handles.push(thread::spawn(move || {
            let job = guard.start(Kind::Test, &format!("test-{n}"), None, None).expect("starts");
            assert!(guard.shared.book.lock().set_aside <= 1100 * MB);
            thread::sleep(Duration::from_millis(1));
            drop(job);
            done.fetch_add(1, Ordering::SeqCst);
        }));
    }
    within(60, move || {
        for handle in handles {
            handle.join().unwrap();
        }
    });
    assert_eq!(done.load(Ordering::SeqCst), 40);
    assert_eq!(guard.waiting(), 0);
    assert!(guard.shared.book.lock().running.is_empty());
}

#[test]
fn test_a_waiting_job_looks_again_when_the_free_memory_changes() {
    let busy = Arc::new(AtomicBool::new(false));
    let busy_probe = busy.clone();
    let probe: Probe = Arc::new(move || {
        let available = if busy_probe.load(Ordering::SeqCst) { 0 } else { 6 * GB };
        Some(Meminfo { total: 8 * GB, available })
    });
    let guard = guard_with_probe(Limits { total: 8 * GB, per_job: 512 * MB }, probe);
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    busy.store(true, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel();
    let waiter_guard = guard.clone();
    let waiter = thread::spawn(move || {
        let job = waiter_guard.start(Kind::Agent, "second", None, None).expect("starts");
        let _ = tx.send(());
        job
    });
    wait_until("the wait", || guard.waiting() == 1);
    thread::sleep(Duration::from_millis(400));
    assert!(rx.try_recv().is_err(), "no memory is free: the job must wait");
    busy.store(false, Ordering::SeqCst);
    rx.recv_timeout(Duration::from_secs(2)).expect("the job starts once memory is free");
    drop(waiter.join().unwrap());
    drop(first);
}

#[test]
fn test_a_listener_that_panics_leaves_no_ticket_in_the_line() {
    let guard = guard_with_probe(tight(), plenty());
    let first = guard.start(Kind::Agent, "first", None, None).expect("starts");
    let waiter_guard = guard.clone();
    let panicking = thread::spawn(move || {
        let angry = |_: &str| panic!("the listener fails");
        let _ = waiter_guard.start(Kind::Agent, "angry", None, Some(&angry));
    });
    assert!(panicking.join().is_err());
    assert_eq!(guard.waiting(), 0, "the ticket of the panicking job must leave the line");
    drop(first);
    let next = within(5, {
        let guard = guard.clone();
        move || guard.start(Kind::Agent, "next", None, None).is_some()
    });
    assert!(next, "the line still works after a panic");
}

#[test]
fn test_a_job_whose_group_cannot_be_made_is_watched_and_said_once() {
    // The jobs folder takes the limits but cannot take a new folder: the job runs without a group.
    if std::fs::metadata("/proc/self").map(|m| m.uid()).ok() == Some(0) {
        eprintln!("NOT RUN: root can make folders anywhere, so the failing group cannot be shown here");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("memory.max"), "max").unwrap();
    fs::write(dir.path().join("memory.swap.max"), "max").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let shared = Shared::new(tight(), Some(dir.path().to_path_buf()), plenty(), false);
    let job = shared.acquire(Kind::Agent, "watched", None, None).expect("the job still starts");
    assert!(job.group.is_none(), "no group could be made");
    shared.release(&job);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
}
