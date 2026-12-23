use super::*;
use serde_json::json;
use std::os::unix::fs::symlink;

#[test]
fn names_under_outputs() {
    for (name, want) in [("outputs/a/b.txt", Some("a/b.txt")), ("a.txt", Some("a.txt")), ("outputs/outputs/x", Some("outputs/x")),
                         ("", None), ("outputs/", None), ("/etc/passwd", None), ("outputs//etc", None), ("../x", None),
                         ("a/../b", None), ("a/./b", None), ("a//b", None), ("a/", None)] {
        assert_eq!(rel_name(name).as_deref(), want, "{name}");
    }
}

#[test]
fn inside_refuses_links_and_what_is_outside() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    write(&folder.join("outputs/a.txt"), "a").unwrap();
    write(&dir.path().join("secret.txt"), "s").unwrap();
    symlink(dir.path().join("secret.txt"), folder.join("link.txt")).unwrap();
    symlink(dir.path(), folder.join("up")).unwrap();
    assert_eq!(inside(&folder, "outputs/a.txt"), Some(folder.join("outputs/a.txt").canonicalize().unwrap()));
    for bad in ["", "link.txt", "up/secret.txt", "../secret.txt", "outputs", "missing.txt", "/etc/passwd"] {
        assert_eq!(inside(&folder, bad), None, "{bad}");
    }
}

#[test]
fn a_needle_is_found_wherever_the_pieces_are_cut() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big");
    for at in [0, SCAN_CHUNK - 3, SCAN_CHUNK, 2 * SCAN_CHUNK - 1, 2 * SCAN_CHUNK + 40] {
        let mut data = vec![b'x'; 2 * SCAN_CHUNK + 50];
        data[at..at + 6].copy_from_slice(b"needle");
        fs::write(&path, &data).unwrap();
        assert!(file_has(&path, &["other", "needle"]).unwrap(), "{at}");
        assert!(!file_has(&path, &["needles"]).unwrap(), "{at}");
    }
    fs::write(&path, b"").unwrap();
    assert!(!file_has(&path, &["n"]).unwrap());
    assert!(!file_has(&path, &[] as &[&str]).unwrap());
    assert!(file_has(&dir.path().join("missing"), &["n"]).is_err());
}

#[test]
fn the_tests_of_a_checker() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["test_b.py", "a/test_a.py", "a-b/test_c.py", "made.py", "notes.txt", "a/made.py"] {
        write(&dir.path().join(name), name).unwrap();
    }
    symlink(dir.path().join("test_b.py"), dir.path().join("link.py")).unwrap();
    let names: Vec<String> = test_files(dir.path()).keys().cloned().collect();
    assert_eq!(names, ["a/made.py", "a/test_a.py", "a-b/test_c.py", "test_b.py"], "sorted part by part, as Python sorts paths");
    assert!(test_files(&dir.path().join("missing")).is_empty());
}

#[test]
fn files_are_written_read_only_and_folders_are_emptied() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    let files = Files::from([("sub/test_a.py".to_string(), "x = 1\n".to_string())]);
    write_files(&folder, &files, true).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder.join("sub/test_a.py")), 0o444);
    copy_read_only(&folder.join("sub/test_a.py"), &folder.join("previous/deep/test_a.py")).unwrap();
    assert_eq!(mode(&folder.join("previous/deep/test_a.py")), 0o444);
    dump(&folder.join("cases/cases.json"), &json!(["é", {"a": 1.0}])).unwrap();
    assert_eq!(fs::read_to_string(folder.join("cases/cases.json")).unwrap(), "[\n \"é\",\n {\n  \"a\": 1.0\n }\n]");
    reset(&folder).unwrap();
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    reset(&dir.path().join("new/one")).unwrap();
    assert!(dir.path().join("new/one").is_dir());
}

#[test]
fn the_head_of_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ruler.py");
    write(&path, &"é".repeat(TEXT_HEAD + 5)).unwrap();
    assert_eq!(head_of(Some(&path)), "é".repeat(TEXT_HEAD));
    write(&path, "short").unwrap();
    assert_eq!(head_of(Some(&path)), "short");
    assert_eq!((head_of(None), head_of(Some(dir.path()))), (String::new(), String::new()));
}
