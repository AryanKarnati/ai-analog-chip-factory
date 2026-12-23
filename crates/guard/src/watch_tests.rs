use super::*;
use crate::queue::{Meminfo, Probe};
use crate::{calm_probe, guard_with_probe, Kind, Limits, GB, MB};
use std::cell::Cell;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// A python3 program that holds `mb` megabytes and waits.
fn holding(mb: u64) -> Command {
    let mut command = Command::new("python3");
    command.arg("-c").arg(format!("import time; x = bytearray(b'x') * ({mb} << 20); time.sleep(6)"));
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
    for (child, mb) in [(&a_large, 60), (&a_small, 20), (&b_only, 10), (&outside, 80)] {
        until_it_holds(child, mb);
    }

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
         m.write(b'x' * (60 << 20)); time.sleep(6)",
    );
    let child = KillOnDrop(shared.spawn().expect("spawns"));
    until_it_holds(&child, 60);
    let mem = status_memory(child.0.id() as i32).expect("the process has a status");
    assert!(mem >= 50 * MB, "shared pages must count: {mem}");
}

/// Waits until the program has taken its memory, for at most 5 seconds: on a busy computer it takes a while.
fn until_it_holds(child: &KillOnDrop, mb: u64) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while status_memory(child.0.id() as i32).is_none_or(|mem| mem < mb * MB) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Looks at the jobs (as the watch does every half second) until `done` says so, for at most 10 seconds.
fn looks_until(guard: &crate::Guard, mut done: impl FnMut() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let mut watcher = Watcher::default();
    while !done() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
        watcher.tick(&guard.shared);
    }
}

/// How many programs of a job are alive now, counted by their tag.
fn tagged_alive(mark: &str, job: u64) -> usize {
    scan(mark).jobs.values().filter(|id| **id == job).count()
}

/// How many of the children ended by a signal (after a short wait for them).
fn killed_by_signal(children: &mut [KillOnDrop]) -> usize {
    std::thread::sleep(Duration::from_millis(300));
    children.iter_mut().filter_map(|c| c.0.try_wait().ok().flatten()).filter(|s| s.signal().is_some()).count()
}

fn sleeping(seconds: u32) -> Command {
    let mut command = Command::new("sleep");
    command.arg(seconds.to_string());
    command
}

#[test]
fn test_stop_all_ends_a_shell_that_forks_and_exits_in_a_loop() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let job = guard.start(Kind::Test, "forker", None, None).expect("starts");
    let mut shell = Command::new("sh");
    shell.arg("-c").arg("while :; do (sleep 5 &); done");
    job.enter(&mut shell);
    let mut root = KillOnDrop(shell.spawn().expect("sh starts"));
    std::thread::sleep(Duration::from_millis(300));
    let id = job.rec.id;
    assert!(tagged_alive(&guard.mark(), id) > 1, "the loop has started programs");
    guard.stop_all();
    assert_eq!(tagged_alive(&guard.mark(), id), 0, "no program of the job is left");
    assert_eq!(ended_by_signal(&mut root.0), Some(libc::SIGKILL));
}

#[test]
fn test_stop_marked_ends_a_shell_loop_left_by_an_earlier_factory() {
    let mark = "5eed5eed5eed5eed";
    let mut shell = Command::new("sh");
    shell.arg("-c").arg("while :; do sleep 5 & sleep 0.004; done").env(TAG, format!("{mark}-7"));
    let mut root = KillOnDrop(shell.spawn().expect("sh starts"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(tagged_alive(mark, 7) > 1, "the loop has started programs");
    stop_marked(mark);
    assert_eq!(tagged_alive(mark, 7), 0, "no program with the mark is left");
    assert_eq!(ended_by_signal(&mut root.0), Some(libc::SIGKILL));
}

#[test]
fn test_a_program_found_is_stopped_before_it_is_killed() {
    let mut child = KillOnDrop(sleeping(6).spawn().expect("sleep starts"));
    let pid = child.0.id() as i32;
    let mut first = proc_now(pid);
    let mut states = Vec::new();
    let mut find = || {
        states.push(read_stat(pid).map(|s| s.state));
        first.take().into_iter().collect::<Vec<Proc>>()
    };
    stop_found(&mut find);
    assert!(states.contains(&Some('T')), "the program was stopped first: {states:?}");
    assert_eq!(ended_by_signal(&mut child.0), Some(libc::SIGKILL));
}

#[test]
fn test_a_pid_that_is_another_program_now_is_not_signalled() {
    let mut child = KillOnDrop(sleeping(6).spawn().expect("sleep starts"));
    let real = proc_now(child.0.id() as i32).expect("alive");
    let other = Proc { start: real.start + 1, ..real };
    assert!(!signal_if_same(other, libc::SIGKILL));
    assert!(still_running(&mut child.0), "the other program is kept");
}

#[test]
fn test_stop_looks_again_while_new_programs_appear() {
    // Each of the first three looks finds a program that was not there before: the stop must look on, round after round.
    let mut started: Vec<KillOnDrop> = Vec::new();
    let mut fresh_programs = 0;
    let mut find = || {
        if fresh_programs < 3 {
            fresh_programs += 1;
            let child = sleeping(6).spawn().expect("sleep starts");
            let pid = child.id() as i32;
            started.push(KillOnDrop(child));
            return proc_now(pid).into_iter().collect::<Vec<Proc>>();
        }
        Vec::new()
    };
    stop_found(&mut find);
    assert!(ROUNDS.with(Cell::get) >= 3, "one round for each new program: {}", ROUNDS.with(Cell::get));
    for child in started.iter_mut() {
        assert_eq!(ended_by_signal(&mut child.0), Some(libc::SIGKILL), "every program found is killed");
    }
}

#[test]
fn test_a_program_seen_at_the_last_look_is_stopped_after_its_parent_ended() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let job = guard.start(Kind::Test, "orphan", None, None).expect("starts");
    let mut shell = Command::new("sh");
    shell.arg("-c").arg("env -i sleep 6 & sleep 6");
    job.enter(&mut shell);
    let mut root = shell.spawn().expect("sh starts");
    let root_pid = root.id() as i32;
    std::thread::sleep(Duration::from_millis(300));
    Watcher::default().tick(&guard.shared);
    let seen: Vec<Proc> = job.rec.watch.lock().seen.clone();
    let mark = guard.mark();
    let orphan = seen.iter().copied().find(|p| p.pid != root_pid && tagged_job(p.pid, &mark).is_none());
    let orphan = orphan.expect("the untagged program is seen at the look");
    // SAFETY: the pid is the shell this test started; it is killed and reaped here.
    unsafe { libc::kill(root_pid, libc::SIGKILL) };
    let _ = root.wait();
    std::thread::sleep(Duration::from_millis(100));
    job.stop();
    let gone = read_stat(orphan.pid).is_none_or(|s| s.start != orphan.start || s.state == 'Z');
    assert!(gone, "the program that was seen is still stopped");
}

#[test]
fn test_only_the_tag_of_this_factory_counts() {
    let mut child = KillOnDrop(
        sleeping(6).env(TAG, "0123456789abcdef-4").spawn().expect("sleep starts"),
    );
    let pid = child.0.id() as i32;
    // The environment of a process that was just started may still be the parent's for a moment.
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while tagged_job(pid, "0123456789abcdef").is_none() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(tagged_job(pid, "0123456789abcdef"), Some(4));
    assert_eq!(tagged_job(pid, queue::process_mark()), None, "a tag of another factory is not ours");
    let _ = child.0.kill();
}

#[test]
fn test_memory_in_a_memfd_counts_for_a_job_without_a_group() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 256 * MB }, calm_probe());
    let job = guard.start(Kind::Test, "memfd", None, None).expect("starts");
    let mut program = Command::new("python3");
    program.arg("-c").arg(
        "import os, time\nfd = os.memfd_create('blob')\nfor _ in range(300): os.write(fd, b'x' * (1 << 20))\ntime.sleep(6)",
    );
    job.enter(&mut program);
    let mut child = KillOnDrop(program.spawn().expect("python starts"));
    looks_until(&guard, || job.memory_kills() > 0);
    assert_eq!(ended_by_signal(&mut child.0), Some(libc::SIGKILL), "300 MB in a memfd is over the 256 MB limit");
}

#[test]
fn test_a_memfd_that_a_program_maps_is_counted_once() {
    let mut program = Command::new("python3");
    program.arg("-c").arg(
        "import os, mmap, time\nfd = os.memfd_create('blob')\nos.ftruncate(fd, 100 << 20)\n\
         m = mmap.mmap(fd, 100 << 20)\nchunk = b'x' * (1 << 20)\nfor i in range(100): m[i << 20:(i + 1) << 20] = chunk\n\
         print('full', flush=True)\ntime.sleep(6)",
    );
    let mut child = KillOnDrop(program.stdout(std::process::Stdio::piped()).spawn().expect("python starts"));
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(child.0.stdout.as_mut().unwrap()), &mut line).unwrap();
    assert_eq!(line, "full\n");
    let pid = child.0.id() as i32;
    let programs = watched_programs(vec![proc_now(pid).expect("alive")], 0, 0);
    let mem = programs[0].mem;
    assert!((90 * MB..150 * MB).contains(&mem), "about 100 MB, not twice: {mem}");
    let _ = child.0.kill();
}

#[test]
fn test_a_program_that_moves_to_another_process_group_is_counted_once() {
    use std::io::{BufRead, BufReader, Write};
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let job = guard.start(Kind::Test, "moves", None, None).expect("starts");
    let mut program = Command::new("python3");
    program
        .arg("-c")
        .arg("import os\nheld = b'x' * (100 << 20)\nprint('holds', flush=True)\ninput()\nos.setpgid(0, 0)\n\
              print('moved', flush=True)\ninput()")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    job.enter(&mut program);
    let mut child = KillOnDrop(program.spawn().expect("python starts"));
    let (mut to, from) = (child.0.stdin.take().unwrap(), child.0.stdout.take().unwrap());
    let mut lines = BufReader::new(from).lines();
    let mut watcher = Watcher::default();
    assert_eq!(lines.next().unwrap().unwrap(), "holds");
    watcher.tick(&guard.shared);
    let first = job.rec.used.load(Ordering::Relaxed);
    to.write_all(b"\n").unwrap();
    assert_eq!(lines.next().unwrap().unwrap(), "moved");
    watcher.tick(&guard.shared);
    let second = job.rec.used.load(Ordering::Relaxed);
    assert!((100 * MB..150 * MB).contains(&first), "{first}");
    assert!((100 * MB..150 * MB).contains(&second), "about 100 MB, not twice: {second}");
}

#[test]
fn test_a_job_over_its_limit_loses_programs_until_it_is_under() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 100 * MB }, calm_probe());
    let job = guard.start(Kind::Test, "many", None, None).expect("starts");
    let mut kids = Vec::new();
    for _ in 0..4 {
        let mut program = holding(40);
        job.enter(&mut program);
        kids.push(KillOnDrop(program.spawn().expect("python starts")));
    }
    for kid in &kids {
        until_it_holds(kid, 40);
    }
    Watcher::default().tick(&guard.shared);
    assert_eq!(killed_by_signal(&mut kids), 2, "160 MB over 100 MB: two programs stop, 80 MB is left");
    assert_eq!(job.memory_kills(), 2);
}

#[test]
fn test_the_total_is_kept_by_stopping_programs_until_it_is_under() {
    let guard = guard_with_probe(Limits { total: 300 * MB, per_job: GB }, calm_probe());
    let job = guard.start(Kind::Test, "pair", None, None).expect("starts");
    let mut kids = Vec::new();
    for _ in 0..2 {
        let mut program = holding(160);
        job.enter(&mut program);
        kids.push(KillOnDrop(program.spawn().expect("python starts")));
    }
    looks_until(&guard, || job.memory_kills() > 0);
    assert_eq!(killed_by_signal(&mut kids), 1, "320 MB over the 300 MB total: one program stops");
    assert_eq!(job.memory_kills(), 1);
}

#[test]
fn test_a_panic_in_a_look_is_noted_once_and_the_watch_goes_on() {
    let fail = Arc::new(AtomicBool::new(true));
    let failing = fail.clone();
    let probe: Probe = Arc::new(move || {
        if failing.load(Ordering::SeqCst) {
            panic!("the probe fails");
        }
        Some(Meminfo { total: 8 * GB, available: 6 * GB })
    });
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, probe);
    let mut watcher = Watcher::default();
    let mut noted = false;
    assert!(watcher.look(&guard.shared, &mut noted), "the panic is caught and noted");
    fail.store(false, Ordering::SeqCst);
    assert!(!watcher.look(&guard.shared, &mut noted), "the next look runs");
    fail.store(true, Ordering::SeqCst);
    assert!(!watcher.look(&guard.shared, &mut noted), "a second panic is not noted again");
    assert!(noted);
}

#[test]
fn test_a_look_reads_the_process_table_only_for_jobs_without_a_group() {
    let limits = Limits { total: 4 * GB, per_job: 2 * GB };
    let jobs = tempfile::tempdir().unwrap();
    let grouped = crate::guard_with_groups(limits, jobs.path().to_path_buf(), calm_probe());
    let _job = grouped.start(Kind::Test, "grouped", None, None).expect("starts");
    let mut watcher = Watcher::default();
    let before = SCANS.with(Cell::get);
    watcher.tick(&grouped.shared);
    assert_eq!(SCANS.with(Cell::get), before, "a job with a group needs no look over the computer");

    let plain = guard_with_probe(limits, calm_probe());
    let _other = plain.start(Kind::Test, "plain", None, None).expect("starts");
    let before = SCANS.with(Cell::get);
    watcher.tick(&plain.shared);
    assert!(SCANS.with(Cell::get) > before, "a job without a group is looked for");
}

/// Prints what one look costs, with a job that has a group: the look as it is, and a full look over the computer
/// (what every look cost before). Run with --ignored --nocapture.
#[test]
#[ignore]
fn measure_one_look() {
    let limits = Limits { total: 4 * GB, per_job: 2 * GB };
    let jobs = tempfile::tempdir().unwrap();
    let grouped = crate::guard_with_groups(limits, jobs.path().to_path_buf(), calm_probe());
    let _job = grouped.start(Kind::Test, "grouped", None, None).expect("starts");
    let mut watcher = Watcher::default();
    let runs = 200;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        watcher.tick(&grouped.shared);
    }
    let with_group = started.elapsed() / runs;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        let _ = scan(&grouped.shared.mark);
    }
    let full_look = started.elapsed() / runs;
    let processes = fs::read_dir("/proc").map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())).count()).unwrap_or(0);
    println!("processes {processes}: one look with a job with a group {with_group:?}; one look over the computer {full_look:?}");
}

#[test]
fn test_forked_programs_that_share_pages_are_not_counted_for_each_program() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 256 * MB }, calm_probe());
    let job = guard.start(Kind::Test, "forked", None, None).expect("starts");
    let mut program = Command::new("python3");
    program.arg("-c").arg(
        r#"import os, time
data = b'x' * (100 << 20)
for _ in range(3):
    if os.fork() == 0:
        time.sleep(6)
        os._exit(0)
time.sleep(6)"#,
    );
    job.enter(&mut program);
    let mut child = KillOnDrop(program.spawn().expect("python starts"));
    std::thread::sleep(Duration::from_millis(1500));
    let mut watcher = Watcher::default();
    for _ in 0..4 {
        watcher.tick(&guard.shared);
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(job.memory_kills(), 0, "100 MB shared by four programs is about 100 MB, under the 256 MB limit");
    let used = job.rec.used.load(Ordering::Relaxed);
    assert!(used < 256 * MB, "used: {used}");
    assert!(still_running(&mut child.0));
}

#[test]
fn test_a_memfd_with_one_mapped_page_counts_its_other_blocks() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 256 * MB }, calm_probe());
    let job = guard.start(Kind::Test, "memfd-page", None, None).expect("starts");
    let mut program = Command::new("python3");
    program.arg("-c").arg(
        "import os, mmap, time\nfd = os.memfd_create('blob')\nfor _ in range(300): os.write(fd, b'x' * (1 << 20))\n\
         m = mmap.mmap(fd, 4096)\nm[0]\ntime.sleep(6)",
    );
    job.enter(&mut program);
    let mut child = KillOnDrop(program.spawn().expect("python starts"));
    looks_until(&guard, || job.memory_kills() > 0);
    assert_eq!(ended_by_signal(&mut child.0), Some(libc::SIGKILL), "299 MB of the file are not mapped, so they count");
}

#[test]
fn test_a_program_whose_main_thread_ended_is_stopped_with_its_threads() {
    let guard = guard_with_probe(Limits { total: 4 * GB, per_job: 2 * GB }, calm_probe());
    let job = guard.start(Kind::Test, "threads", None, None).expect("starts");
    let mut program = Command::new("python3");
    program.arg("-c").arg(
        "import ctypes, threading\nlibc = ctypes.CDLL(None)\n\
         threading.Thread(target=lambda: libc.sleep(60), daemon=True).start()\nlibc.pthread_exit(None)",
    );
    job.enter(&mut program);
    let child = KillOnDrop(program.spawn().expect("python starts"));
    let pid = child.0.id() as i32;
    let until = Instant::now() + Duration::from_secs(5);
    while !read_stat(pid).is_some_and(|s| s.state == 'Z') && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(has_threads(pid), "the main thread ended, another thread runs on");
    job.stop();
    let until = Instant::now() + Duration::from_secs(3);
    while has_threads(pid) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!has_threads(pid), "the thread that runs on is stopped too");
}

#[test]
fn test_cheap_memory_counts_swap_and_precise_memory_is_the_share() {
    let status = "Name:\tpython\nRssAnon:\t  1000 kB\nRssShmem:\t  200 kB\nVmSwap:\t    50 kB\n";
    assert_eq!(cheap_memory(status), Some((1000 + 200 + 50) * 1024));
    let rollup = "Rss: 9 kB\nPss: 300 kB\nPss_Anon:\t 100 kB\nPss_Shmem:\t 20 kB\nSwapPss:\t 5 kB\n";
    assert_eq!(precise_memory(rollup), Some((100 + 20 + 5) * 1024));
    assert_eq!(precise_memory("Pss: 300 kB\n"), None, "without the fields the estimate is used");
}

#[test]
fn test_resident_pages_of_a_file_come_from_its_mappings() {
    let text = "7f00-7f10 rw-s 00000000 00:0d 4242 /memfd:blob (deleted)\nRss: 8 kB\nAnonymous: 0 kB\n\
                7f20-7f30 r--p 00000000 08:02 77 /usr/lib/x\nRss: 4 kB\nAnonymous: 1 kB\n";
    let pages = file_pages(text);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].0, (libc::makedev(0, 13), 4242));
    assert_eq!(pages[0].1, 8 * 1024);
    assert_eq!(pages[1].1, 3 * 1024, "the anonymous pages of a mapping are not the file's");
}

#[test]
fn test_a_files_blocks_less_its_resident_pages_and_never_under_zero() {
    let id = (1, 2);
    let resident = HashMap::from([(id, 4096)]);
    let mut counted = HashSet::new();
    assert_eq!(files_memory(&[(id, 300 * MB)], &resident, &mut counted), 300 * MB - 4096);
    assert_eq!(files_memory(&[(id, 4096)], &HashMap::from([(id, 8192)]), &mut HashSet::new()), 0);
    assert_eq!(files_memory(&[(id, 100), (id, 100)], &HashMap::new(), &mut HashSet::new()), 100, "each file once");
}

#[test]
fn test_the_precise_memory_is_read_only_near_a_limit() {
    assert!(!near_limit(80, 100, 0));
    assert!(near_limit(81, 100, 0));
    assert!(near_limit(81, 0, 100));
    assert!(!near_limit(1 << 40, 0, 0), "no limit, nothing to be near");
}
