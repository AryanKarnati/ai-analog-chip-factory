use super::*;

#[test]
fn test_total_and_swap_limits_of_the_jobs_folder_are_written() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("memory.max"), "max").unwrap();
    fs::write(dir.path().join("memory.swap.max"), "max").unwrap();
    set_total(dir.path(), 6_553_600_000).unwrap();
    assert_eq!(fs::read_to_string(dir.path().join("memory.max")).unwrap(), "6553600000");
    assert_eq!(fs::read_to_string(dir.path().join("memory.swap.max")).unwrap(), "0");
}

#[test]
fn test_a_job_group_gets_its_own_limit_and_no_swap() {
    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), 9, 200_000_000).unwrap();
    assert_eq!(fs::read_to_string(job.join("memory.max")).unwrap(), "200000000");
    assert_eq!(fs::read_to_string(job.join("memory.swap.max")).unwrap(), "0");
    // Real cgroup files vanish with the group; these plain files of the test must go first.
    for file in ["memory.max", "memory.swap.max", "pids.max"] {
        let _ = fs::remove_file(job.join(file));
    }
    assert!(remove(&job));
    assert!(!job.exists());
}

#[test]
fn test_nested_groups_are_removed_deepest_first() {
    let dir = tempfile::tempdir().unwrap();
    let job = dir.path().join("job-1");
    fs::create_dir_all(job.join("nested").join("deeper")).unwrap();
    let order = tree(&job);
    assert_eq!(order.first(), Some(&job.join("nested").join("deeper")));
    assert_eq!(order.last(), Some(&job));
    assert!(remove(&job));
    assert!(!job.exists());
}

#[test]
fn test_remove_of_a_missing_group_is_done() {
    let dir = tempfile::tempdir().unwrap();
    assert!(remove(&dir.path().join("never-made")));
}

#[test]
fn test_a_job_group_is_limited_to_1024_processes() {
    let dir = tempfile::tempdir().unwrap();
    let job = make_job(dir.path(), 12, 200_000_000).unwrap();
    assert_eq!(fs::read_to_string(job.join("pids.max")).unwrap(), "1024");
    for file in ["memory.max", "memory.swap.max", "pids.max"] {
        let _ = fs::remove_file(job.join(file));
    }
    assert!(remove(&job));
}

#[test]
fn test_kill_all_kills_a_program_that_cgroup_kill_leaves_behind() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("sleep").arg("6").spawn().unwrap();
    fs::write(dir.path().join("cgroup.procs"), child.id().to_string()).unwrap();
    kill_all(dir.path());
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL), "the listed program is killed as well");
}
