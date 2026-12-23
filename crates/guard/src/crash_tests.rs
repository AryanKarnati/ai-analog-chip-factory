use super::*;
use crate::Place;
use factory_core::Error;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

/// The lock is held while a test forks: a fork copies the open file for a moment, and the copy keeps the lock. The crash
/// tests therefore run one at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn note_of(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join(LOCK_FILE)).unwrap()).unwrap()
}

#[test]
fn test_second_take_fails_while_the_first_is_held() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (first, last) = RunLock::take(dir.path(), "http://127.0.0.1:1", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::NoNote);
    match RunLock::take(dir.path(), "http://127.0.0.1:2", &Place::Watch) {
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
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://a", &Place::Watch).unwrap();
    lock.beat();
    lock.started();
    drop(lock);
    let (_next, last) = RunLock::take(dir.path(), "http://b", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::Clean);
}

#[test]
fn test_drop_without_started_is_cut_off() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://a", &Place::Watch).unwrap();
    drop(lock);
    let (_next, last) = RunLock::take(dir.path(), "http://b", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }), "{last:?}");
}

#[test]
fn test_started_then_drop_is_clean_again() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://a", &Place::Watch).unwrap();
    lock.started();
    drop(lock);
    let (_next, last) = RunLock::take(dir.path(), "http://b", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::Clean);
}

#[test]
fn test_a_failed_start_after_a_clean_end_is_no_crash() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://a", &Place::Watch).unwrap();
    lock.started();
    drop(lock);
    let (failed, _) = RunLock::take(dir.path(), "http://b", &Place::Watch).unwrap();
    drop(failed);                                    // it could not open its database, say
    let (_next, last) = RunLock::take(dir.path(), "http://c", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::Clean);
}

#[test]
fn test_panic_is_not_a_clean_end() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let outcome = std::panic::catch_unwind(move || {
        let (_lock, _) = RunLock::take(&path, "http://panics", &Place::Watch).unwrap();
        panic!("the factory fails");
    });
    assert!(outcome.is_err());
    let (_next, last) = RunLock::take(dir.path(), "http://b", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }), "{last:?}");
}

#[test]
fn test_note_written_by_hand_without_clean_is_cut_off() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let note = r#"{"pid": 1, "address": "http://old", "started_at": 1.0, "seen_at": 5.0, "clean": false}"#;
    fs::write(dir.path().join(LOCK_FILE), note).unwrap();
    let (_lock, last) = RunLock::take(dir.path(), "http://new", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::CutOff { last_seen: 5.0 });
}

#[test]
fn test_note_that_is_not_json_is_cut_off_at_its_modification_time() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(LOCK_FILE), "this is not json").unwrap();
    let (_lock, last) = RunLock::take(dir.path(), "http://new", &Place::Watch).unwrap();
    let now = now();
    match last {
        LastEnd::CutOff { last_seen } => assert!(last_seen > now - 60.0 && last_seen <= now + 1.0, "{last_seen}"),
        LastEnd::Clean | LastEnd::NoNote => panic!("an unreadable note is a cut off factory"),
    }
}

#[test]
fn test_an_empty_note_is_cut_off_and_a_missing_one_is_no_note() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(LOCK_FILE), "").unwrap();
    let (lock, last) = RunLock::take(dir.path(), "http://new", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }), "an empty note is a cut off factory: {last:?}");
    drop(lock);
    let empty = tempfile::tempdir().unwrap();
    let (_lock, last) = RunLock::take(empty.path(), "http://new", &Place::Watch).unwrap();
    assert_eq!(last, LastEnd::NoNote);
}

#[test]
fn test_note_names_the_jobs_folder_and_the_mark() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://n", &Place::Watch).unwrap();
    let note = note_of(dir.path());
    assert!(note["jobs"].is_null());
    assert_eq!(note["mark"], queue::process_mark());
    assert_eq!(note["clean"], false);
    lock.started();
    drop(lock);
    assert_eq!(note_of(dir.path())["clean"], true);
    let groups = Place::Groups(PathBuf::from("/sys/fs/cgroup/x/jobs"));
    let (_lock, _) = RunLock::take(dir.path(), "http://n", &groups).unwrap();
    assert_eq!(note_of(dir.path())["jobs"], "/sys/fs/cgroup/x/jobs");
}

#[test]
fn test_only_the_folder_shape_of_a_factory_scope_is_stopped() {
    let _serial = serial();
    let good = "/sys/fs/cgroup/user.slice/analog-chip-factory-123.scope/jobs";
    assert!(is_jobs_folder_under(CGROUP_ROOT, good));
    assert!(!is_jobs_folder_under(CGROUP_ROOT, "/home/aryan/jobs"));
    assert!(!is_jobs_folder_under(CGROUP_ROOT, "/sys/fs/cgroup/user.slice/app.scope/jobs"));
    assert!(!is_jobs_folder_under(CGROUP_ROOT, "/sys/fs/cgroup/user.slice/analog-chip-factory-1.scope/server"));
    assert!(!is_jobs_folder_under(CGROUP_ROOT, "/sys/fs/cgroup/analog-chip-factory-1.scope/../jobs"));
}

/// The sleeping child of the watch test: a program tagged with a mark that an earlier factory wrote into its note.
fn tagged_sleep(tag: &str) -> Child {
    Command::new("sh")
        .arg("-c")
        .arg("exec sleep 6")
        .env(watch::TAG, tag)
        .spawn()
        .expect("sh starts")
}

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

#[test]
fn test_what_a_cut_off_factory_left_running_is_stopped_by_its_mark() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let mark = "f00dbeef00c0ffee";
    let note = json!({"pid": 999_999_999, "address": "http://old", "started_at": 1.0, "seen_at": 5.0, "clean": false,
                      "jobs": null, "mark": mark});
    fs::write(dir.path().join(LOCK_FILE), note.to_string()).unwrap();
    let mut left = tagged_sleep(&format!("{mark}-3"));
    let mut other = tagged_sleep("0123456789abcdef-3");
    let (_lock, last) = RunLock::take(dir.path(), "http://new", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }));
    assert_eq!(ended_by_signal(&mut left), Some(libc::SIGKILL), "the left over program is stopped");
    assert!(matches!(other.try_wait(), Ok(None)), "a program of another mark is kept");
    let _ = other.kill();
    let _ = other.wait();
}

/// Runs only in the child process that test_process_ended_without_drop starts: it takes the lock and forgets it, so
/// that the process ends without the note being marked clean.
#[test]
fn cut_off_child() {
    let _serial = serial();
    let Some(dir) = std::env::var_os("GUARD_CRASH_DIR") else { return };
    let (lock, _) = RunLock::take(Path::new(&dir), "http://child", &Place::Watch).unwrap();
    std::mem::forget(lock);
}

#[test]
fn test_process_ended_without_drop_is_cut_off() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash::tests::cut_off_child", "--test-threads=1", "--nocapture"])
        .env("GUARD_CRASH_DIR", dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::thread::sleep(Duration::from_millis(10));
    let (_lock, last) = RunLock::take(dir.path(), "http://parent", &Place::Watch).unwrap();
    match last {
        LastEnd::CutOff { last_seen } => assert!(last_seen > 0.0),
        LastEnd::Clean | LastEnd::NoNote => panic!("the child never said it stopped"),
    }
}

#[test]
fn test_a_folder_that_cannot_be_written_is_named_in_the_error() {
    // SAFETY: geteuid only reads the process's user id.
    if unsafe { libc::geteuid() } == 0 {
        return; // as root every folder can be written: nothing to check
    }
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("runs");
    std::fs::create_dir(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let refused = RunLock::take(&folder, "http://127.0.0.1:1", &Place::Watch).err();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = refused.map(|e| e.to_string()).unwrap_or_default();
    assert_eq!(text, format!("The factory cannot write to {}: permission denied.", folder.join(LOCK_FILE).display()));
}

#[test]
fn test_a_copy_of_a_runs_folder_stops_nothing() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let mark = "c0ffee00c0ffee00";
    let note = json!({"pid": 999_999_999, "address": "http://old", "started_at": 1.0, "seen_at": 5.0, "clean": false,
                      "jobs": null, "mark": mark, "folder": "/somewhere/else", "inode": [1, 2], "pid_started": 7});
    fs::write(dir.path().join(LOCK_FILE), note.to_string()).unwrap();
    let mut left = tagged_sleep(&format!("{mark}-3"));
    let (_lock, last) = RunLock::take(dir.path(), "http://copy", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }));
    assert!(matches!(left.try_wait(), Ok(None)), "a copy of the folder must not stop the live factory's programs");
    let _ = left.kill();
    let _ = left.wait();
}

#[test]
fn test_a_note_of_a_factory_that_still_lives_stops_nothing() {
    use std::os::unix::fs::MetadataExt;
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let mark = "11ce11ce11ce11ce";
    let path = dir.path().join(LOCK_FILE);
    fs::write(&path, "{}").unwrap();
    let meta = fs::metadata(&path).unwrap();
    let folder = fs::canonicalize(dir.path()).unwrap().display().to_string();
    let note = json!({"pid": std::process::id(), "address": "http://live", "started_at": 1.0, "seen_at": 5.0,
                      "clean": false, "jobs": null, "mark": mark, "folder": folder,
                      "inode": [meta.dev(), meta.ino()], "pid_started": process_started()});
    fs::write(&path, note.to_string()).unwrap();
    let mut left = tagged_sleep(&format!("{mark}-3"));
    let (_lock, last) = RunLock::take(dir.path(), "http://second", &Place::Watch).unwrap();
    assert!(matches!(last, LastEnd::CutOff { .. }));
    assert!(matches!(left.try_wait(), Ok(None)), "the note's factory is alive: its programs stay");
    let _ = left.kill();
    let _ = left.wait();
}

#[test]
fn test_an_old_note_stops_its_programs_only_when_its_pid_is_gone() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let mark = "01d01d01d01d01d0";
    let note = json!({"pid": std::process::id(), "address": "http://old", "started_at": 1.0, "seen_at": 5.0,
                      "clean": false, "jobs": null, "mark": mark});
    fs::write(dir.path().join(LOCK_FILE), note.to_string()).unwrap();
    let mut left = tagged_sleep(&format!("{mark}-3"));
    let (lock, _) = RunLock::take(dir.path(), "http://new", &Place::Watch).unwrap();
    assert!(matches!(left.try_wait(), Ok(None)), "an old note whose pid is alive stops nothing");
    drop(lock);
    let _ = left.kill();
    let _ = left.wait();
}

#[test]
fn test_beat_writes_a_newer_time() {
    let _serial = serial();
    let dir = tempfile::tempdir().unwrap();
    let (lock, _) = RunLock::take(dir.path(), "http://beat", &Place::Watch).unwrap();
    let first = note_of(dir.path())["seen_at"].as_f64().unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    lock.beat();
    let second = note_of(dir.path())["seen_at"].as_f64().unwrap();
    assert!(second > first, "the note says the factory is still alive: {first} then {second}");
    drop(lock);
}

#[test]
fn test_a_jobs_group_of_a_scope_with_a_process_in_its_server_group_is_not_killed() {
    let root = tempfile::tempdir().unwrap();
    let scope = root.path().join("analog-chip-factory-7.scope");
    let jobs = scope.join("jobs");
    fs::create_dir_all(scope.join("server")).unwrap();
    fs::create_dir_all(&jobs).unwrap();
    let (root_text, jobs_text) = (root.path().to_str().unwrap(), jobs.to_str().unwrap());
    fs::write(scope.join("server").join("cgroup.procs"), "4242\n").unwrap();
    assert!(!may_kill_group(root_text, jobs_text), "a scope with a live process belongs to a factory that lives");
    fs::write(scope.join("server").join("cgroup.procs"), "").unwrap();
    assert!(may_kill_group(root_text, jobs_text), "an empty scope is the cut off factory's");
}
