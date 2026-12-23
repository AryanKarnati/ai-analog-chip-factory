use super::*;
use factory_core::Error;
use std::process::Command;
use std::time::Duration;

#[test]
fn test_second_take_fails_while_the_first_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let (first, last) = RunLock::take(dir.path(), "http://127.0.0.1:1").unwrap();
    assert_eq!(last, LastEnd::Clean);
    match RunLock::take(dir.path(), "http://127.0.0.1:2") {
        Err(Error::Invalid(text)) => assert_eq!(
            text,
            format!(
                "The factory already works in this folder: http://127.0.0.1:1 (process {}). \
                 Use its website, or stop it first.",
                std::process::id()
            )
        ),
        Err(other) => panic!("unexpected error {}", other.kind()),
        Ok(_) => panic!("the second factory must not start"),
    }
    drop(first);
}

#[test]
fn test_clean_end_is_seen_by_the_next_factory() {
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://a").unwrap();
    lock.beat();
    drop(lock);
    let (_next, last) = RunLock::take(dir.path(), "http://b").unwrap();
    assert_eq!(last, LastEnd::Clean);
}

#[test]
fn test_note_written_by_hand_without_clean_is_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let note = r#"{"pid": 1, "address": "http://old", "started_at": 1.0, "seen_at": 5.0, "clean": false}"#;
    std::fs::write(dir.path().join(LOCK_FILE), note).unwrap();
    let (_lock, last) = RunLock::take(dir.path(), "http://new").unwrap();
    assert_eq!(last, LastEnd::CutOff { last_seen: 5.0 });
}

#[test]
fn test_note_that_is_not_json_is_cut_off_at_its_modification_time() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LOCK_FILE), "this is not json").unwrap();
    let (_lock, last) = RunLock::take(dir.path(), "http://new").unwrap();
    let now = now();
    match last {
        LastEnd::CutOff { last_seen } => assert!(last_seen > now - 60.0 && last_seen <= now + 1.0, "{last_seen}"),
        LastEnd::Clean => panic!("an unreadable note is a cut off factory"),
    }
}

#[test]
fn test_missing_or_empty_note_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LOCK_FILE), "").unwrap();
    let (lock, last) = RunLock::take(dir.path(), "http://new").unwrap();
    assert_eq!(last, LastEnd::Clean);
    drop(lock);
    let empty = tempfile::tempdir().unwrap();
    let (_lock, last) = RunLock::take(empty.path(), "http://new").unwrap();
    assert_eq!(last, LastEnd::Clean);
}

/// Runs only in the child process that test_process_ended_without_drop starts: it takes the lock and forgets it, so
/// that the process ends without the note being marked clean.
#[test]
fn cut_off_child() {
    let Some(dir) = std::env::var_os("GUARD_CRASH_DIR") else { return };
    let (lock, _) = RunLock::take(std::path::Path::new(&dir), "http://child").unwrap();
    std::mem::forget(lock);
}

#[test]
fn test_process_ended_without_drop_is_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash::tests::cut_off_child", "--test-threads=1", "--nocapture"])
        .env("GUARD_CRASH_DIR", dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::thread::sleep(Duration::from_millis(10));
    let (_lock, last) = RunLock::take(dir.path(), "http://parent").unwrap();
    match last {
        LastEnd::CutOff { last_seen } => assert!(last_seen > 0.0),
        LastEnd::Clean => panic!("the child never said it stopped"),
    }
}
