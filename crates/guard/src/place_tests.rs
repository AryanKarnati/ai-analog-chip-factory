use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

/// The child of test_settle_falls_back_when_the_real_call_would_be_refused: it only runs with GUARD_PLACE_CHILD set.
#[test]
fn settle_child() {
    if std::env::var_os("GUARD_PLACE_CHILD").is_none() {
        return;
    }
    let (place, note) = settle(&[]);
    println!("PLACE={:?} NOTE={}", place, note.unwrap_or_default());
}

/// A systemd-run that refuses the OOMPolicy property the factory asks for, and accepts everything else.
const REFUSES_OOM_POLICY: &str = "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in OOMPolicy=*) exit 1;; esac; done\nexit 0\n";

#[test]
fn test_settle_falls_back_when_the_real_call_would_be_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("systemd-run");
    fs::write(&fake, REFUSES_OOM_POLICY).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap_or_default());
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "place::tests::settle_child", "--test-threads=1", "--nocapture"])
        .env("GUARD_PLACE_CHILD", "1")
        .env("PATH", path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("PLACE=Watch"), "the probe must refuse the place: {text}");
    assert!(text.contains("watches"), "the reason is said plainly: {text}");
}
