//! Tests for testrun.rs (DESIGN.md §5.2). Test files really run, in a subprocess.
use super::*;
use factory_guard::{Guard, Limits, Place};
use factory_core::util::realpath;
use std::os::unix::fs::{PermissionsExt, symlink};
use factory_core::util::Signal;
use factory_guard::GB;
use std::time::Duration;
use factory_guard::MB;

fn bench(timeout_s: f64) -> Bench {
    Bench {
        machine: Machine::here(),
        guard: Guard::off(),
        label: "test".into(),
        python: None,
        hidden_root: None,
        sealed: Files::new(),
        jail: None,
        timeout_s,
        cancel: None,
    }
}

fn files(pairs: &[(&str, &str)]) -> Files {
    pairs.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect()
}

/// One part: its name and its files, each text a &str or a String.
macro_rules! part {
    ($name:expr, [$(($file:expr, $text:expr)),* $(,)?]) => {
        ($name.to_string(), [$(($file.to_string(), $text.to_string())),*].into_iter().collect::<Files>())
    };
}

fn approach(tmp: &Path, outputs: &[(&str, &str)]) -> PathBuf {
    let root = tmp.join("approach-0");
    for sub in ["outputs", "inputs", "tools"] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    for (name, text) in outputs {
        fs::write(root.join("outputs").join(name), text).unwrap();
    }
    root
}

/// A test that prints its verdict with the given metrics (a Python dict literal).
fn pass_script(metrics: &str) -> String {
    format!("import json\nprint(json.dumps({{'pass': True, 'metrics': {metrics}}}))\n")
}

fn run(b: &Bench, parts: &[Part], approach: &Path, answer: &Value) -> TestOutcome {
    run_tests(b, parts, approach, answer, None, None)
}

fn empty_answer_for_tests() -> Value {
    json!({"numbers": []})
}

#[test]
fn test_passing_test_passes_with_metrics() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{'x': 1}"))])],
                  &approach(tmp.path(), &[]), &empty_answer_for_tests());
    assert!(out.passed);
    assert_eq!(out.case, None);
    assert_eq!(out.metrics, json!({"x": 1}).as_object().unwrap().clone());
    assert_eq!(out.details, vec![json!({"name": "test_a.py", "part": "open", "passed": true, "exit": 0,
                                        "tail": out.details[0]["tail"]})]);
}

#[test]
fn test_failing_json_case_becomes_the_case() {
    let script = "import json, sys\nprint(json.dumps({'pass': False, 'case': 'the sum is wrong'}))\nsys.exit(1)\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("the sum is wrong"));
    assert_eq!(out.details[0]["passed"], json!(false));
    assert_eq!(out.details[0]["exit"], json!(1));
}

#[test]
fn test_failing_exit_code_without_json_uses_output_tail() {
    let script = "print('line one')\nprint('the file is missing')\nraise SystemExit(3)\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.details[0]["exit"], json!(3));
    assert!(out.case.unwrap_or_default().contains("the file is missing"));
}

#[test]
fn test_json_pass_false_with_exit_zero_fails() {
    let script = "import json\nprint(json.dumps({'pass': False, 'case': 'bad'}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("bad"));
    assert_eq!(out.details[0]["exit"], json!(0));
}

#[test]
fn test_timeout_fails_with_case() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(0.5), &[part!("open", [("test_slow.py", "import time\ntime.sleep(10)\n")])],
                  &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("timed out after 0.5 s"));
    assert_eq!(out.details[0]["exit"], Value::Null);
}

/// F35: a file without a verdict says nothing about what was made, also when it is hidden or another file passes.
#[test]
fn test_a_file_that_the_clock_stops_is_the_fault_of_the_test() {
    let tmp = tempfile::tempdir().unwrap();
    let good = "print('{\"pass\": true}')\n";
    let slow = "import time\ntime.sleep(10)\n";
    let out = run(&bench(2.0), &[part!("open", [("test_a.py", good)]), part!("hidden", [("test_slow.py", slow)])],
                  &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    let fault = out.fault.unwrap_or_default();
    assert!(fault.starts_with("test_slow.py: It was stopped after 2 s with what the maker handed over"), "{fault}");
    // a verdict that came in time is one, also a no
    let no = "print('{\"pass\": false, \"case\": \"too wide\"}')\n";
    let out = run(&bench(30.0), &[part!("hidden", [("test_a.py", no)])], &approach(tmp.path(), &[]), &json!({}));
    assert_eq!((out.passed, out.fault), (false, None));
}

#[test]
fn test_verify_hook_fails_without_running_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[]);
    let seen = Mutex::new(Vec::new());
    let marker = tmp.path().join("ran.txt");
    let script = format!("import pathlib\npathlib.Path({:?}).write_text('ran')\nprint('{{\"pass\": true}}')\n",
                         marker.display().to_string());
    let verify = |tools: &Path| {
        seen.lock().push(tools.to_path_buf());
        vec!["tools/check.py differs from its checksum".to_string()]
    };
    let out = run_tests(&bench(30.0), &[part!("open", [("test_a.py", &script)])], &approach, &json!({}), None,
                        Some(&verify));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("A ruler was changed: tools/check.py differs from its checksum"));
    assert!(out.details.is_empty());
    assert!(!marker.exists());
    assert_eq!(*seen.lock(), vec![approach.join("tools")]);
}

#[test]
fn test_verify_hook_returning_nothing_lets_tests_run() {
    let tmp = tempfile::tempdir().unwrap();
    let verify = |_: &Path| Vec::new();
    let out = run_tests(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])],
                        &approach(tmp.path(), &[]), &json!({}), None, Some(&verify));
    assert!(out.passed);
}

#[test]
fn test_every_file_that_breaks_gives_its_case() {
    let broken = |case: &str| format!("import json, sys\nprint(json.dumps({{'pass': False, 'case': '{case}'}}))\nsys.exit(1)\n");
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", &broken("the gain is low")), ("test_b.py", &broken("the noise is high"))]),
                                  part!("hidden", [("test_hidden.py", &broken("it breaks when hot"))])],
                  &approach(tmp.path(), &[]), &json!({}));
    assert_eq!(out.case.as_deref(), Some("the gain is low\nAlso: the noise is high\nAlso: Hidden test: it breaks when hot"));
}

#[test]
fn test_hidden_output_is_redacted_and_case_prefixed() {
    let secret = "SECRET-HIDDEN-SEED-4411";
    let long_case = "x".repeat(2000);
    let script = format!("import json, sys\nprint('{secret}')\n\
                          print(json.dumps({{'pass': False, 'case': '{long_case}'}}))\nsys.exit(1)\n");
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_open.py", &pass_script("{}"))]),
                                  part!("hidden", [("test_hidden.py", &script)])],
                  &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    let case = out.case.clone().unwrap_or_default();
    assert!(case.starts_with("Hidden test: "));
    assert!(case.chars().count() <= 900);
    let hidden = out.details.iter().find(|d| d["part"] == "hidden").unwrap();
    assert_eq!(hidden["tail"], json!("(hidden)"));
    assert_eq!(hidden["passed"], json!(false));
    assert!(!serde_json::to_string(&out.details).unwrap().contains(secret));
    assert!(!case.contains(secret));
}

#[test]
fn test_no_test_files_is_not_passed() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("helper.py", "x = 1\n")])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert!(out.details.is_empty());
    assert!(out.case.is_some());
}

#[test]
fn test_empty_parts_list_is_not_passed() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
}

#[test]
fn test_environment_points_at_copies_and_result() {
    let script = "import json, os\n\
                  r = json.load(open(os.environ['FACTORY_RESULT']))\n\
                  ok = (r['n'] == 7 and os.path.isdir(os.environ['FACTORY_OUTPUTS'])\n\
                  \x20     and os.path.isdir(os.environ['FACTORY_INPUTS']) and os.path.isdir(os.environ['FACTORY_TOOLS'])\n\
                  \x20     and os.environ.get('PYTHONDONTWRITEBYTECODE') == '1')\n\
                  print(json.dumps({'pass': ok, 'metrics': {'n': r['n']}}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_env.py", script)])], &approach(tmp.path(), &[]),
                  &json!({"n": 7, "numbers": []}));
    assert!(out.passed);
    assert_eq!(out.metrics, json!({"n": 7}).as_object().unwrap().clone());
}

#[test]
fn test_outputs_are_copied_into_the_test_folder() {
    let script = "import os, json\n\
                  text = open(os.path.join(os.environ['FACTORY_OUTPUTS'], 'data.txt')).read()\n\
                  print(json.dumps({'pass': text == 'hello'}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_out.py", script)])],
                  &approach(tmp.path(), &[("data.txt", "hello")]), &json!({}));
    assert!(out.passed);
}

#[test]
fn test_metrics_from_all_files_are_merged() {
    let tmp = tempfile::tempdir().unwrap();
    let parts = [part!("open", [("test_a.py", &pass_script("{'a': 1, 'shared': 'first'}")),
                                ("test_b.py", &pass_script("{'b': 2, 'shared': 'second'}"))])];
    let out = run(&bench(30.0), &parts, &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed);
    assert_eq!(out.metrics, json!({"a": 1, "b": 2, "shared": "second"}).as_object().unwrap().clone());
    let names: Vec<&Value> = out.details.iter().map(|d| &d["name"]).collect();
    assert_eq!(names, vec![&json!("test_a.py"), &json!("test_b.py")]);
}

#[test]
fn test_one_failing_file_fails_the_part() {
    let tmp = tempfile::tempdir().unwrap();
    let parts = [part!("open", [("test_a.py", &pass_script("{}")), ("test_b.py", "raise SystemExit(2)\n")])];
    let out = run(&bench(30.0), &parts, &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    let passed: Vec<Value> = out.details.iter().map(|d| d["passed"].clone()).collect();
    assert_eq!(passed, vec![json!(true), json!(false)]);
}

#[test]
fn test_hidden_failure_without_json_case_never_leaks_output() {
    let secret = "SECRET-LINE-9182-DO-NOT-LEAK";
    let script = format!("print('{secret}')\nraise SystemExit(1)\n");
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("hidden", [("test_hidden.py", &script)])], &approach(tmp.path(), &[]),
                  &json!({}));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("Hidden test: test_hidden.py failed."));
    assert!(!serde_json::to_string(&out.details).unwrap().contains(secret));
}

fn alive(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()) != Some("Z"),
        Err(_) => false,
    }
}

#[test]
fn test_dangling_symlink_in_outputs_fails_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[]);
    symlink("missing-target.txt", approach.join("outputs").join("link.txt")).unwrap();
    let script = "import os\nopen(os.path.join(os.environ['FACTORY_OUTPUTS'], 'link.txt')).read()\n";
    let out = run(&bench(30.0), &[part!("open", [("test_link.py", script)])], &approach, &json!({}));
    assert!(!out.passed);
    assert!(out.case.as_deref().is_some_and(|c| !c.is_empty()));
    assert_eq!(out.details[0]["exit"], json!(1));
}

#[test]
fn test_a_hidden_case_that_quotes_the_hidden_file_is_withheld() {
    let cases = [
        ("the gain is 3 dB too low", "Hidden test: the gain is 3 dB too low"),
        ("SEEDS = [8231, 77, 1904] broke it", "Hidden test: test_hidden.py failed."),
        ("FACTORY-CANARY-1234", "Hidden test: test_hidden.py failed."),
    ];
    for (case, told) in cases {
        let script = format!("import json, sys\nSEEDS = [8231, 77, 1904]\n# FACTORY-CANARY-1234\n\
                              print(json.dumps({{'pass': False,\n    'case': {}}}))\nsys.exit(1)\n", py::repr_str(case));
        let tmp = tempfile::tempdir().unwrap();
        let out = run(&bench(30.0), &[part!("hidden", [("test_hidden.py", &script)])],
                      &approach(tmp.path(), &[]), &json!({}));
        assert_eq!(out.case.as_deref(), Some(told), "for {case}");
    }
}

#[test]
fn test_hidden_metrics_are_not_in_the_outcome() {
    let open_script = "import json\nprint(json.dumps({'pass': True, 'metrics': {'x': 2}}))\n";
    let hidden_script = "import json\nprint(json.dumps({'pass': True, 'metrics': {'secret_score': 99}}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let parts = [part!("open", [("test_open.py", open_script)]), part!("hidden", [("test_hidden.py", hidden_script)])];
    let out = run(&bench(30.0), &parts, &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed);
    assert_eq!(out.metrics, json!({"x": 2}).as_object().unwrap().clone());
    assert!(!out.metrics.contains_key("secret_score"));
}

#[test]
fn test_timeout_kills_grandchildren() {
    let tmp = tempfile::tempdir().unwrap();
    let pidfile = tmp.path().join("grandchild.pid");
    let script = format!("import subprocess, time, pathlib\n\
                          p = subprocess.Popen(['sleep', '30'])\n\
                          pathlib.Path({:?}).write_text(str(p.pid))\n\
                          time.sleep(30)\n", pidfile.display().to_string());
    let started = Instant::now();
    let out = run(&bench(2.0), &[part!("open", [("test_sleep.py", &script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(), Some("timed out after 2 s"));
    let pid: i32 = fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(!alive(pid));
}

#[test]
fn test_ruler_problems_are_prefixed_once() {
    let tmp = tempfile::tempdir().unwrap();
    let verify = |_: &Path| vec!["check-rules (file changed)".to_string(), "run-corners (file is missing)".to_string()];
    let out = run_tests(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])],
                        &approach(tmp.path(), &[]), &json!({}), None, Some(&verify));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(),
               Some("A ruler was changed: check-rules (file changed); run-corners (file is missing)"));
    assert!(out.details.is_empty());
}

#[test]
fn test_copy_exception_returns_could_not_start() {
    // a file nobody may read makes the copy of outputs/ fail (the tests cannot swap the copy function)
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root reads every file, so the copy cannot fail");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[("a.txt", "x")]);
    let locked = approach.join("outputs").join("a.txt");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach, &json!({}));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!out.passed);
    assert!(out.case.unwrap_or_default().starts_with("The test could not start: outputs/ could not be copied"));
}

#[test]
fn test_sealed_items_reach_only_the_hidden_part() {
    let open_script = "import json, os\nprint(json.dumps({'pass': 'FACTORY_SEALED' not in os.environ}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let mut b = bench(30.0);
    b.hidden_root = Some(tmp.path().join("hidden"));
    b.sealed = files(&[("items.json", "[1, 2]")]);
    let parts = [part!("open", [("test_open.py", open_script)]),
                 part!("hidden", [("test_hidden.py", &sealed_check_script("[1, 2]"))])];
    let out = run(&b, &parts, &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed);
    assert_eq!(out.case, None);
}

fn sealed_check_script(expected_items: &str) -> String {
    format!("import json, os\n\
             p = os.environ.get('FACTORY_SEALED', '')\n\
             ok = bool(p) and open(os.path.join(p, 'items.json'), encoding='utf-8').read() == {}\n\
             print(json.dumps({{'pass': ok, 'case': 'sealed items are wrong'}}))\n", py::repr_str(expected_items))
}

#[test]
fn test_hidden_part_sees_an_empty_sealed_folder_when_none_are_given() {
    let script = "import json, os\nprint(json.dumps({'pass': os.path.isdir(os.environ['FACTORY_SEALED'])}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&bench(30.0), &[part!("hidden", [("test_hidden.py", script)])], &approach(tmp.path(), &[]),
                  &json!({}));
    assert!(out.passed);
}

#[test]
fn test_hidden_folder_is_made_in_hidden_root_private_and_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let seen = tmp.path().join("seen.txt");
    let script = format!("import json, os, stat\n\
                          open({:?}, 'w').write(os.getcwd() + ' ' + oct(stat.S_IMODE(os.stat('.').st_mode)))\n\
                          print(json.dumps({{'pass': True}}))\n", seen.display().to_string());
    let hidden_root = tmp.path().join("hidden-root");
    let mut b = bench(30.0);
    b.hidden_root = Some(hidden_root.clone());
    let out = run(&b, &[part!("hidden", [("test_hidden.py", &script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed);
    let text = fs::read_to_string(&seen).unwrap();
    let (folder, mode) = text.rsplit_once(' ').unwrap();
    assert_eq!(Path::new(folder).parent(), Some(hidden_root.as_path()));
    assert_eq!(mode, "0o700");
    assert_eq!(fs::read_dir(&hidden_root).unwrap().count(), 0);
}

#[test]
fn test_hidden_folder_is_deleted_when_the_test_is_killed() {
    let tmp = tempfile::tempdir().unwrap();
    let hidden_root = tmp.path().join("hidden-root");
    let mut b = bench(0.5);
    b.hidden_root = Some(hidden_root.clone());
    let out = run(&b, &[part!("hidden", [("test_hidden.py", "import time\ntime.sleep(10)\n")])],
                  &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(fs::read_dir(&hidden_root).unwrap().count(), 0);
}

#[test]
fn test_python_argument_runs_the_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let shim = tmp.path().join("shim-python");
    let log = tmp.path().join("log.txt");
    let text = format!("#!/bin/sh\necho ran >> {}\nexec {} \"$@\"\n", log.display(), py_exe());
    fs::write(&shim, text).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let mut b = bench(30.0);
    b.python = Some(shim.display().to_string());
    let out = run(&b, &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed);
    assert_eq!(fs::read_to_string(&log).unwrap(), "ran\n");
}

/// The Python that runs the tests in these tests: the lab's, as the task loop has it.
fn py_exe() -> String {
    Machine::here().lab_python()
}

// check_tests (DESIGN.md §5.5 I)

fn missing(file: &str, package: &str) -> String {
    format!("{file} needs {package}, which is not installed for this Python. If it is something the maker makes, use \
             made.call.")
}

fn base(tmp: &Path) -> PathBuf {
    let base = tmp.join("base");
    fs::create_dir_all(base.join("inputs")).unwrap();
    fs::create_dir_all(base.join("tools")).unwrap();
    fs::write(base.join("inputs").join("order.json"), "{}").unwrap();
    base
}

fn check(b: &Bench, parts: &[Part], base: &Path) -> Vec<String> {
    check_tests_within(b, parts, base, 30.0, CHECK_TEXT_S)
}

#[test]
fn test_check_tests_passes_silently_for_a_test_that_fails_on_nothing() {
    let script = "import json, sys\nprint(json.dumps({'pass': False, 'case': 'no numbers'}))\nsys.exit(1)\n";
    let tmp = tempfile::tempdir().unwrap();
    assert!(check(&bench(30.0), &[part!("open", [("test_a.py", script)])], &base(tmp.path())).is_empty());
}

#[test]
fn test_check_tests_reports_a_test_that_passes_on_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])], &base(tmp.path()));
    assert_eq!(problems, vec![NOTHING_PASSES.to_string()]);
}

#[test]
fn test_check_tests_reports_a_syntax_error_with_file_and_line() {
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", "x = 1\ndef broken(:\n")])],
                         &base(tmp.path()));
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("test_a.py has a syntax error on line 2"));
}

#[test]
fn test_check_tests_reports_a_package_that_is_not_installed() {
    let script = format!("import no_such_package_for_factory_tests\n{}", pass_script("{}"));
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", &script)])], &base(tmp.path()));
    assert_eq!(problems, vec![missing("test_a.py", "no_such_package_for_factory_tests")]);
}

#[test]
fn test_check_tests_reports_a_timeout() {
    let script = format!("import time\ntime.sleep(10)\n{}", pass_script("{}"));
    let tmp = tempfile::tempdir().unwrap();
    let problems = check_tests_within(&bench(30.0), &[part!("open", [("test_slow.py", &script)])],
                                      &base(tmp.path()), 0.5, CHECK_TEXT_S);
    assert_eq!(problems, vec!["test_slow.py did not finish in 0.5 s with nothing made.".to_string()]);
}

#[test]
fn test_check_tests_refuses_ways_around_made_py() {
    let cases = [
        ("import sys; sys.path.insert(0, 'outputs')", "sys.path"),
        ("import subprocess", "subprocess"),
        ("from subprocess import run", "subprocess"),
        ("import importlib.util", "importlib.util"),
        ("from importlib import util", "importlib.util"),
        ("import os, sys\nHERE = os.path.dirname(__file__)\nsys.path.insert(0, os.path.join(HERE, 'outputs'))", "sys.path"),
        ("import importlib.metadata; importlib.import_module('plan')", "importlib.import_module"),
        ("import os; os.system('true')", "os.system"),
        ("from os import popen", "os.popen"),
        ("import os; os.execv('/bin/true', ['true'])", "os.execv"),
        ("import os; os._exit(0)", "os._exit"),
        ("import pickle", "pickle"),
        ("import ctypes", "ctypes"),
        ("exec('x = 1')", "exec"),
        ("eval('1')", "eval"),
        ("from concurrent.futures import ProcessPoolExecutor", "ProcessPoolExecutor"),
        ("load = lambda *a, **k: 0; load('outputs/a.npy', allow_pickle=True)", "allow_pickle=True"),
        ("load = lambda *a, **k: 0; load('outputs/a.pt', weights_only=False)", "weights_only=False"),
    ];
    let failing = "import json, sys\nprint(json.dumps({'pass': False}))\nsys.exit(1)\n";
    for location in ["test_a.py", "helper.py"] {
        for (line, named) in cases {
            let tmp = tempfile::tempdir().unwrap();
            let mut pairs = vec![("test_a.py".to_string(), failing.to_string())];
            if location == "helper.py" {
                pairs.push(("helper.py".to_string(), format!("{line}\n")));
            } else {
                pairs[0].1 = format!("{line}\n{failing}");
            }
            let parts = [("open".to_string(), pairs.into_iter().collect::<Files>())];
            let problems = check(&bench(30.0), &parts, &base(tmp.path()));
            let prefix = format!("{location} uses {named}. ");
            assert_eq!(problems.len(), 1, "for {line} in {location}: {problems:?}");
            assert!(problems[0].starts_with(&prefix) && problems[0].contains("made.run"), "{problems:?}");
        }
    }
}

#[test]
fn test_check_tests_leaves_ordinary_code_alone() {
    let script = "import json, os, re, sys\n\
                  import importlib.metadata\nfrom importlib import metadata\nfrom importlib.metadata import version\n\
                  from pathlib import Path\nsys.path.insert(0, os.path.dirname(__file__))\n\
                  HERE = Path(__file__).resolve().parent\nsys.path.append(str(HERE))\n\
                  class Model:\n    def eval(self): return self\n\
                  Model().eval()\nre.compile('x')\nos.path.join('a', 'b')\n\
                  def load(name, allow_pickle=None, weights_only=None): pass\n\
                  load('outputs/a.npy', allow_pickle=False, weights_only=True)\n\
                  print('never import subprocess', file=sys.stderr)\n\
                  print(json.dumps({'pass': False}))\nsys.exit(1)\n";
    let tmp = tempfile::tempdir().unwrap();
    assert!(check(&bench(30.0), &[part!("open", [("test_a.py", script)])], &base(tmp.path())).is_empty());
}

#[test]
fn test_check_tests_wants_the_verdict_line() {
    let tmp = tempfile::tempdir().unwrap();
    let base = base(tmp.path());
    let asserts = "import os\nassert os.listdir(os.environ['FACTORY_OUTPUTS'])\n";
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", asserts)])], &base);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("test_a.py never prints its last line {\"pass\": true or false"));
    let helper = [part!("open", [
        ("test_a.py", "from helper import say\nsay(False)\n"),
        ("helper.py", "import json, sys\ndef say(ok):\n    print(json.dumps({'pass': ok}))\n    sys.exit(not ok)\n"),
    ])];
    assert!(check(&bench(30.0), &helper, &base).is_empty());
}

#[test]
fn test_check_tests_says_when_a_test_ends_without_its_verdict() {
    let script = "import json\nif False:\n    print(json.dumps({'pass': True}))\n";
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", script)])], &base(tmp.path()));
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("test_a.py: It ended without its last line"));
}

#[test]
fn test_check_tests_hidden_problems_do_not_quote_the_hidden_text() {
    let secret = "SECRET_HIDDEN_CASE_TEXT_123";
    let script = format!("# {secret}\nimport no_such_package_for_factory_tests\n{}", pass_script("{}"));
    let tmp = tempfile::tempdir().unwrap();
    let mut b = bench(30.0);
    b.hidden_root = Some(tmp.path().join("hidden"));
    let problems = check(&b, &[part!("hidden", [("test_hidden.py", &script)])], &base(tmp.path()));
    assert_eq!(problems, vec![missing("test_hidden.py", "no_such_package_for_factory_tests")]);
    assert!(!problems.join(" ").contains(secret));
}

#[test]
fn test_check_tests_without_any_test_file_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("helper.py", "x = 1\n")])], &base(tmp.path()));
    assert_eq!(problems, vec!["No test_*.py file was written, so nothing is tested.".to_string()]);
}

#[test]
fn test_check_tests_keeps_a_passing_part_with_other_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let parts = [part!("open", [("test_a.py", &pass_script("{}"))]),
                 part!("open", [("test_b.py", "def broken(:\n")])];
    let problems = check(&bench(30.0), &parts, &base(tmp.path()));
    assert!(problems.iter().any(|p| p.starts_with("test_b.py has a syntax error")));
    assert!(!problems.contains(&NOTHING_PASSES.to_string()));
}

// selftest_ruler (DESIGN.md §5.5 A)

const GOOD_RULER: &str = r#"import argparse, json, sys
p = argparse.ArgumentParser(description='a ruler')
p.add_argument('--selftest', action='store_true')
a = p.parse_args()
if a.selftest:
    print('selftest ok')
else:
    print(json.dumps({'value': 1}))
"#;

#[test]
fn test_selftest_ruler_is_none_when_help_and_selftest_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let ruler = tmp.path().join("ruler.py");
    fs::write(&ruler, GOOD_RULER).unwrap();
    assert_eq!(selftest_within(&bench(30.0), &ruler, 30.0), None);
}

#[test]
fn test_selftest_ruler_names_the_failing_flag_and_last_line() {
    let tmp = tempfile::tempdir().unwrap();
    let ruler = tmp.path().join("ruler.py");
    let text = GOOD_RULER.replace("print('selftest ok')", "print('planted bad case accepted')\n    sys.exit(4)");
    fs::write(&ruler, text).unwrap();
    assert_eq!(selftest_within(&bench(30.0), &ruler, 30.0),
               Some("ruler.py --selftest failed with exit code 4: planted bad case accepted".to_string()));
}

#[test]
fn test_selftest_ruler_fails_without_help() {
    let tmp = tempfile::tempdir().unwrap();
    let ruler = tmp.path().join("ruler.py");
    fs::write(&ruler, "import sys\nsys.exit(0 if '--selftest' in sys.argv else 1)\n").unwrap();
    let problem = selftest_within(&bench(30.0), &ruler, 30.0);
    assert!(problem.is_some_and(|p| p.starts_with("ruler.py --help failed with exit code 1")));
}

#[test]
fn test_selftest_ruler_times_out() {
    let tmp = tempfile::tempdir().unwrap();
    let ruler = tmp.path().join("ruler.py");
    fs::write(&ruler, "import sys, time\nif '--selftest' in sys.argv:\n    time.sleep(10)\n").unwrap();
    assert_eq!(selftest_within(&bench(30.0), &ruler, 0.5), Some("ruler.py --selftest did not finish in 0.5 s.".into()));
}

#[test]
fn test_check_tests_reports_a_missing_package_even_when_the_test_reads_outputs() {
    let text = format!("import os, no_such_package\nprint(os.environ['FACTORY_OUTPUTS'])\n{}", pass_script("{}"));
    let tmp = tempfile::tempdir().unwrap();
    let problems = check(&bench(30.0), &[part!("open", [("test_a.py", &text)])], &base(tmp.path()));
    assert_eq!(problems, vec![missing("test_a.py", "no_such_package")]);
}

#[test]
fn test_the_open_part_also_runs_under_the_given_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("run");
    let script = "import json, os\nprint(json.dumps({'pass': True, 'metrics': {'here': os.getcwd()}}))\n";
    let mut b = bench(30.0);
    b.hidden_root = Some(root.clone());
    let out = run(&b, &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    let here = out.metrics["here"].as_str().unwrap_or_default().to_string();
    assert!(out.passed && Path::new(&here).parent() == Some(root.as_path()));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn test_tests_get_no_secrets_and_no_login() {
    let tmp = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([
        ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
        ("MY_API_KEY".to_string(), "x".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "y".to_string()),
    ]);
    let mut b = bench(30.0);
    b.machine = Arc::new(Machine::new(tmp.path(), tmp.path(), env));
    let script = "import json, os\nbad = [k for k in ('MY_API_KEY', 'ANTHROPIC_API_KEY') if k in os.environ]\n\
                  print(json.dumps({'pass': not bad, 'case': str(bad)}))\n";
    let out = run(&b, &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed, "{:?}", out.case);
}

// the sandbox (DESIGN.md §5.5 R)

/// The bench of a live order: the lab's Python, in the sandbox that hides the hidden folder.
fn jailed_bench(machine: &Arc<Machine>, hidden: &Path) -> Bench {
    let needs = machine.test_needs(None);
    let machine_for_jail = Arc::clone(machine);
    let hidden = hidden.to_path_buf();
    let jail: Jail = Arc::new(move |root: &Path, shown: &IndexMap<String, PathBuf>| {
        machine_for_jail.jail(root, std::slice::from_ref(&hidden), shown, &needs)
    });
    let mut b = bench(30.0);
    b.python = Some(machine.lab_python());
    b.jail = Some(jail);
    b
}

const JAIL_SCRIPT: &str = "import json, os, socket
def can(f):
    try:
        return bool(f()) or True
    except OSError:
        return False
r = {
    \"own\": can(lambda: open(\"mine.txt\", \"w\").write(\"x\")),
    \"home\": can(lambda: open(OUTSIDE, \"w\").write(\"x\")),
    \"hidden\": can(lambda: open(HIDDEN).read()),
    \"net\": can(lambda: socket.create_connection((\"127.0.0.1\", PORT), 1)),
}
r.pop(\"home\")       # the jail shows an empty home in memory: what is written there is gone with the test
print(json.dumps({\"pass\": r == {\"own\": True, \"hidden\": False, \"net\": False}, \"case\": json.dumps(r)}))
";

#[test]
fn test_a_test_in_the_jail_reaches_only_its_own_folder() {
    let machine = Machine::here();
    if !machine.sandbox_available() {
        eprintln!("skipped: bubblewrap does not start here");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    fs::create_dir_all(runs.join("order-1")).unwrap();
    let secret = runs.join("factory.sqlite");
    fs::write(&secret, "hidden tests").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let outside = machine.home.join("factory-jail-probe");
    let script = JAIL_SCRIPT
        .replace("OUTSIDE", &py::repr_str(&outside.display().to_string()))
        .replace("HIDDEN", &py::repr_str(&secret.display().to_string()))
        .replace("PORT", &port.to_string());
    let parts = [part!("open", [("test_a.py", &script)]), part!("hidden", [("test_b.py", &script)])];
    let mut free = bench(30.0);
    free.hidden_root = Some(runs.join("order-1").join("run"));
    let mut jailed = jailed_bench(&machine, &runs);
    jailed.hidden_root = Some(runs.join("order-1").join("run"));
    let loose = run(&free, &parts, &approach(tmp.path(), &[]), &json!({}));
    let _ = fs::remove_file(&outside);
    let tight = run(&jailed, &parts, &approach(&tmp.path().join("b"), &[]), &json!({}));
    drop(listener);
    assert!(!loose.passed); // the same script does reach out without the jail
    assert!(tight.passed, "{:?}", tight.case);
    assert!(!outside.exists());
}

#[test]
fn test_a_ruler_selftest_runs_in_the_jail() {
    let machine = Machine::here();
    if !machine.sandbox_available() {
        eprintln!("skipped: bubblewrap does not start here");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    fs::create_dir_all(&runs).unwrap();
    let ruler = runs.join("my_ruler.py");
    let text = format!("import os, sys\nsys.exit(1 if os.listdir({}) else 0)\n", py::repr_str(&runs.display().to_string()));
    fs::write(&ruler, text).unwrap();
    assert!(selftest_within(&bench(30.0), &ruler, 30.0).is_some());
    let jailed = jailed_bench(&machine, &runs);
    assert_eq!(selftest_within(&jailed, &ruler, 30.0), None);
}

const INPUT_SCRIPT: &str = "import json, os
limit = json.load(open(os.path.join(os.environ[\"FACTORY_INPUTS\"], \"dep.json\")))[\"limit\"]
tool = open(os.path.join(os.environ[\"FACTORY_TOOLS\"], \"r.py\")).read()
try:
    open(\"inputs/dep.json\", \"w\").write(\"{}\")
    wrote = True
except OSError:
    wrote = False
print(json.dumps({\"pass\": limit == 1 and tool == \"ruler\", \"metrics\": {\"wrote\": wrote}, \"case\": f\"{limit} {tool}\"}))
";

/// The factory's inputs say limit 1; the maker changed its own copies.
fn base_and_edited_approach(tmp: &Path) -> (PathBuf, PathBuf) {
    let base = tmp.join("try");
    let approach = approach(tmp, &[]);
    for (folder, limit, tool) in [(&base, 1, "ruler"), (&approach, 99, "my own ruler")] {
        for sub in ["inputs", "tools"] {
            fs::create_dir_all(folder.join(sub)).unwrap();
        }
        fs::write(folder.join("inputs").join("dep.json"), json!({"limit": limit}).to_string()).unwrap();
        fs::write(folder.join("tools").join("r.py"), tool).unwrap();
    }
    (base, approach)
}

#[test]
fn test_tests_read_the_factorys_inputs_and_tools_not_the_makers_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let (base, approach) = base_and_edited_approach(tmp.path());
    let script = INPUT_SCRIPT.replace("open(\"inputs/dep.json\", \"w\").write(\"{}\")", "raise OSError");
    let parts = [part!("open", [("test_a.py", &script)])];
    let ok = run_tests(&bench(30.0), &parts, &approach, &json!({}), Some(base.as_path()), None);
    assert!(ok.passed);
    assert!(!run(&bench(30.0), &parts, &approach, &json!({})).passed);
}

#[test]
fn test_the_jail_shows_the_inputs_read_only() {
    let machine = Machine::here();
    if !machine.sandbox_available() {
        eprintln!("skipped: bubblewrap does not start here");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (base, approach) = base_and_edited_approach(tmp.path());
    let jailed = jailed_bench(&machine, &tmp.path().join("try"));
    let parts = [part!("open", [("test_a.py", INPUT_SCRIPT)])];
    let out = run_tests(&jailed, &parts, &approach, &json!({}), Some(base.as_path()), None);
    assert!(out.passed && out.metrics == json!({"wrote": false}).as_object().unwrap().clone(), "{:?}", out.case);
    let text = fs::read_to_string(base.join("inputs").join("dep.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!({"limit": 1}));
}

#[test]
fn test_copy_folder_merges_keeps_links_and_says_what_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
    fs::create_dir_all(src.join("die 1")).unwrap();
    fs::write(src.join("die 1").join("-chip.gds"), "gds").unwrap();
    fs::write(src.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("nowhere", src.join("dangling")).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("kept.txt"), "kept").unwrap();
    copy_folder(&src, &dst).unwrap();
    assert_eq!(fs::read_to_string(dst.join("die 1").join("-chip.gds")).unwrap(), "gds");
    assert_eq!(fs::read_to_string(dst.join("kept.txt")).unwrap(), "kept");
    assert!(fs::symlink_metadata(dst.join("dangling")).unwrap().file_type().is_symlink());
    assert!(fs::metadata(dst.join("run.sh")).unwrap().permissions().mode() & 0o100 != 0);
    let err = copy_folder(&tmp.path().join("gone"), &tmp.path().join("other")).unwrap_err();
    assert!(err.to_string().contains("gone/ could not be copied"), "{err}");
}

// the memory text (the guard's kill, §5.2 and the guard of DESIGN-RUST.md §3.4)

fn stopped_run(hidden_case: Option<&str>) -> Run {
    Run {
        passed: false, exit: Some(-9), tail: String::new(), metrics: Map::new(),
        json_case: hidden_case.map(str::to_string), timed_out: false, stderr: String::new(), fault: None,
        memory_stopped: true, timeout_s: 30.0,
    }
}

#[test]
fn test_a_stopped_for_memory_says_so_with_the_limit_to_one_decimal() {
    assert_eq!(memory_text("test_a.py", 3 * GB),
               "test_a.py: the test used more memory than it may (3.0 GB) and was stopped.");
    assert_eq!(memory_text("test_a.py", GB / 2 + GB * 2),
               "test_a.py: the test used more memory than it may (2.5 GB) and was stopped.");
    let case = case_text("test_a.py", &stopped_run(None), false, &Files::new(), 3 * GB);
    assert_eq!(case, "test_a.py: the test used more memory than it may (3.0 GB) and was stopped.");
}

#[test]
fn test_a_hidden_stop_for_memory_keeps_the_hidden_prefix() {
    let case = case_text("test_hidden.py", &stopped_run(None), true, &Files::new(), 3 * GB);
    assert_eq!(case, "Hidden test: test_hidden.py: the test used more memory than it may (3.0 GB) and was stopped.");
}

#[test]
fn test_a_case_that_made_py_wrote_stays_when_the_test_was_stopped() {
    let run = Run { json_case: Some("the sum is wrong".into()), ..stopped_run(None) };
    assert_eq!(case_text("test_a.py", &run, false, &Files::new(), 3 * GB), "the sum is wrong");
}

// ───────────────────────── links, folders and cancelled waits ─────────────────────────

const LINK_OUT: &str = "is a link that leads out of outputs/. Put the file itself there.";

/// Runs one test with one link in outputs/ (name, target) and returns the outcome's case.
fn case_with_link(name: &str, target: &str) -> Option<String> {
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[]);
    fs::write(approach.join("result.json"), "{}").unwrap();
    fs::create_dir_all(approach.join("sealed")).unwrap();
    fs::write(approach.join("sealed").join("item"), "hidden").unwrap();
    symlink(target, approach.join("outputs").join(name)).unwrap();
    run(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach, &json!({})).case
}

#[test]
fn test_a_link_that_leads_out_of_outputs_is_found_however_it_is_written() {
    // a link to a folder inside outputs/ is fine; ".." after such a link goes where the link really leads
    let leaks = [
        ("x", "d/../result.json"),   // d -> . : ".." is applied to outputs/, not to the text
        ("y", "chain"),              // chain -> down, down -> ../result.json
        ("z", "d/../sealed/item"),
        ("w", "../nowhere"),         // a dangling link that leads out
    ];
    for (name, target) in leaks {
        let tmp = tempfile::tempdir().unwrap();
        let approach = approach(tmp.path(), &[]);
        fs::create_dir_all(approach.join("sealed")).unwrap();
        fs::write(approach.join("sealed").join("item"), "hidden").unwrap();
        symlink(".", approach.join("outputs").join("d")).unwrap();
        symlink("down", approach.join("outputs").join("chain")).unwrap();
        symlink("../result.json", approach.join("outputs").join("down")).unwrap();
        symlink(target, approach.join("outputs").join(name)).unwrap();
        let out = run(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach, &json!({}));
        let case = out.case.unwrap_or_default();
        assert!(case.starts_with(&format!("outputs/{name} ")) || case.starts_with("outputs/chain ")
                || case.starts_with("outputs/down ") || case.starts_with("outputs/w "),
                "{target} at {name}: {case}");
        assert!(case.ends_with(LINK_OUT), "{case}");
    }
    assert_eq!(case_with_link("v", "../../secret").as_deref().map(|c| c.ends_with(LINK_OUT)), Some(true));
}

#[test]
fn test_links_that_stay_inside_outputs_are_fine() {
    // a folder link to itself, and a dangling link that names nothing outside
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[("a.txt", "x")]);
    symlink(".", approach.join("outputs").join("d")).unwrap();
    symlink("a.txt", approach.join("outputs").join("ok")).unwrap();
    symlink("d/a.txt", approach.join("outputs").join("via")).unwrap();
    symlink("missing.txt", approach.join("outputs").join("gone")).unwrap();
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach, &json!({}));
    assert!(out.passed, "{:?}", out.case);
}

#[test]
fn test_realpath_is_the_question_the_link_check_asks() {
    let tmp = tempfile::tempdir().unwrap();
    let outputs = realpath(&tmp.path().join("o"));
    fs::create_dir_all(&outputs).unwrap();
    symlink(".", outputs.join("d")).unwrap();
    assert_eq!(realpath(&outputs.join("d").join("..")), realpath(outputs.parent().unwrap()));
}

#[test]
fn test_a_locked_folder_of_a_hidden_test_is_removed_too() {
    let tmp = tempfile::tempdir().unwrap();
    let hidden_root = tmp.path().join("hidden-root");
    let script = "import json, os\nos.mkdir('locked')\nopen('locked/x', 'w').write('x')\n\
                  os.chmod('locked', 0)\nprint(json.dumps({'pass': True}))\n";
    let mut b = bench(30.0);
    b.hidden_root = Some(hidden_root.clone());
    let out = run(&b, &[part!("hidden", [("test_hidden.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed, "{:?}", out.case);
    assert_eq!(fs::read_dir(&hidden_root).unwrap().count(), 0);
}

fn alive_pid(pidfile: &Path) -> bool {
    fs::read_to_string(pidfile).ok().and_then(|t| t.trim().parse::<i32>().ok()).is_some_and(alive)
}

/// A real guard in control groups needs a delegated scope: the test runs itself again in one, with the variable set.
fn in_a_scope(test: &str) -> Option<bool> {
    if std::env::var_os("TESTRUN_IN_SCOPE").is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let scope = ["--user", "--scope", "--quiet", "--collect", "-p", "Delegate=yes", "--"];
    let probe = std::process::Command::new("systemd-run").args(scope).arg("true").status();
    if !probe.is_ok_and(|status| status.success()) {
        return None;
    }
    let status = std::process::Command::new("systemd-run")
        .args(scope).arg(exe)
        .args(["--exact", test, "--nocapture"])
        .env("TESTRUN_IN_SCOPE", "1").env("FACTORY_OWN_PLACE", "1")
        .status().ok()?;
    Some(status.success())
}

#[test]
fn test_a_child_that_keeps_writing_after_the_test_ended_is_stopped_before_its_folder_goes() {
    match in_a_scope("testrun::tests::test_a_child_that_keeps_writing_after_the_test_ended_is_stopped_before_its_folder_goes") {
        Some(ok) => return assert!(ok, "the test failed inside its scope"),
        None if std::env::var_os("TESTRUN_IN_SCOPE").is_none() => {
            eprintln!("skipped: systemd-run does not start here");
            return;
        }
        None => {}
    }
    let (place, note) = factory_guard::place::settle(&[]);
    let Place::Groups(_) = place else { panic!("no control groups in the scope: {note:?}") };
    let tmp = tempfile::tempdir().unwrap();
    let hidden_root = tmp.path().join("hidden-root");
    let pidfile = tmp.path().join("child.pid");
    // the child writes into its folder all the time, and makes that folder again when it is gone
    let child = "import os, pathlib, sys\nfolder = sys.argv[1]\nwhile True:\n    os.makedirs(folder, exist_ok=True)\n\
                 \x20   pathlib.Path(folder, 'keep.txt').write_text('x')\n";
    // the test ends only once the child writes into the folder: the job must stop it while it is still writing
    let script = [
        "import json, os, subprocess, sys, pathlib, time".to_string(),
        format!("p = subprocess.Popen([sys.executable, '-c', {child:?}, os.getcwd()], start_new_session=True,"),
        "    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)".to_string(),
        format!("pathlib.Path({:?}).write_text(str(p.pid))", pidfile.display().to_string()),
        "for _ in range(500):".to_string(),
        "    if pathlib.Path('keep.txt').exists(): break".to_string(),
        "    time.sleep(0.01)".to_string(),
        "print(json.dumps({'pass': True}))".to_string(),
    ]
    .join("\n")
        + "\n";
    let guard = Guard::new(Limits { total: 2 * GB, per_job: GB }, Place::Groups(
        match &place { Place::Groups(dir) => dir.clone(), Place::Watch => unreachable!() }));
    let mut b = bench(10.0);
    b.guard = guard;
    b.hidden_root = Some(hidden_root.clone());
    let out = run(&b, &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(out.passed, "{:?}", out.case);
    assert!(!alive_pid(&pidfile), "the child still runs after the job ended");
    assert_eq!(fs::read_dir(&hidden_root).unwrap().count(), 0);
}

fn holder_guard() -> (Arc<Guard>, factory_guard::Job) {
    // a total that one test job fits in, but not two
    let guard = Guard::new(Limits { total: 600 * MB, per_job: 600 * MB }, Place::Watch);
    let holder = guard.start(Kind::Test, "holder", None, None).expect("the first job starts");
    (guard, holder)
}

#[test]
fn test_a_cancelled_wait_is_not_a_failed_test() {
    let (guard, _holder) = holder_guard();
    let cancel = Signal::new();
    cancel.set();
    let mut b = bench(30.0);
    b.guard = guard;
    b.cancel = Some(Arc::new(cancel));
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&b, &[part!("open", [("test_a.py", &pass_script("{}"))])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.fault.as_deref(), Some(NOT_RUN));
    assert_eq!(out.case.as_deref(), Some(NOT_RUN));
    assert!(out.details.is_empty());
    assert_eq!(check_tests_within(&b, &[part!("open", [("test_a.py", &pass_script("{}"))])], &base(tmp.path()), 30.0,
                                  CHECK_TEXT_S), vec![NOT_RUN.to_string()]);
    assert_eq!(selftest_within(&b, &tmp.path().join("missing.py"), 30.0), Some(NOT_RUN.to_string()));
}

// memory: a real guard with a small limit (a test takes 300 MB, its job may use 100 MB)

const MEMORY_HOG: &str = "import json, time\na = bytearray(b'x') * (300 * 2 ** 20)\ntime.sleep(30)\n\
                          print(json.dumps({'pass': True}))\n";

fn small_guard() -> Arc<Guard> {
    Guard::new(Limits { total: GB, per_job: 100 * MB }, Place::Watch)
}

#[test]
fn test_a_test_stopped_for_memory_fails_with_the_memory_text() {
    let mut b = bench(20.0);
    b.guard = small_guard();
    let tmp = tempfile::tempdir().unwrap();
    let out = run(&b, &[part!("open", [("test_m.py", MEMORY_HOG)])], &approach(tmp.path(), &[]), &json!({}));
    assert!(!out.passed);
    assert_eq!(out.case.as_deref(),
               Some("test_m.py: the test used more memory than it may (0.1 GB) and was stopped."));
    assert_eq!(out.details[0]["exit"], json!(-9));
}

#[test]
fn test_a_memory_stop_counts_as_a_problem_of_the_check_not_as_a_test_that_can_fail() {
    let mut b = bench(20.0);
    b.guard = small_guard();
    let tmp = tempfile::tempdir().unwrap();
    let problems = check_tests_within(&b, &[part!("open", [("test_m.py", MEMORY_HOG)])], &base(tmp.path()), 20.0,
                                      CHECK_TEXT_S);
    assert_eq!(problems, vec!["test_m.py: the test used more memory than it may (0.1 GB) and was stopped.".to_string()]);
}

// the reading of the verdict line, as Python reads it

#[test]
fn test_python_json_reads_nan_infinity_huge_numbers_and_lone_surrogates() {
    let tmp = tempfile::tempdir().unwrap();
    let cases: [(&str, bool, Option<&str>); 4] = [
        (r#"print('{"pass": true, "metrics": {"snr": NaN}}')"#, true, None),
        (r#"print('{"pass": false, "metrics": {"x": Infinity}, "case": "too big"}')"#, false, Some("too big")),
        (r#"print('{"pass": false, "case": "huge", "metrics": {"x": 1e400}}')"#, false, Some("huge")),
        (r#"print('{"pass": false, "case": "bad \\ud800 here"}')"#, false, Some("bad \u{FFFD} here")),
    ];
    for (line, passed, case) in cases {
        let out = run(&bench(30.0), &[part!("open", [("test_a.py", line)])], &approach(tmp.path(), &[]), &json!({}));
        assert_eq!(out.passed, passed, "{line}");
        assert_eq!(out.case.as_deref(), case, "{line}");
    }
}

#[test]
fn test_a_case_is_stripped_the_way_python_strips_it() {
    let tmp = tempfile::tempdir().unwrap();
    let script = r#"print('{"pass": false, "case": "\\u001cbad\\u001c"}')"#;
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    assert_eq!(out.case.as_deref(), Some("bad"));
}

// the outcome's fault and the maker's programs in the second sandbox

#[test]
fn test_run_tests_sets_the_fault_when_the_test_breaks_a_rule() {
    let tmp = tempfile::tempdir().unwrap();
    let approach = approach(tmp.path(), &[("plan.py", "print('loaded')\n")]);
    let out = run(&bench(30.0), &[part!("open", [("test_a.py", "import os\nos.system('python outputs/plan.py')\n")])],
                  &approach, &json!({}));
    assert!(!out.passed);
    assert_eq!(out.fault.as_deref(),
               Some("test_a.py: The test starts a program by itself: python outputs/plan.py. Use made.run."));
}

#[test]
fn test_a_makers_program_runs_in_the_second_sandbox_under_run_tests() {
    let machine = Machine::here();
    if !machine.sandbox_available() {
        eprintln!("skipped: bubblewrap does not start here");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let secret = tmp.path().join("runs").join("secret.txt");
    fs::create_dir_all(secret.parent().unwrap()).unwrap();
    fs::write(&secret, "hidden").unwrap();
    let probe = format!("try:\n    open({:?}).read()\n    print('can')\nexcept OSError:\n    print('cannot')\n",
                        secret.display().to_string());
    let test = "import json, made\n\
                r = made.run(['python', 'outputs/probe.py'])\n\
                print(json.dumps({'pass': r.stdout == 'cannot\\n', 'case': r.stdout + r.stderr}))\n";
    let make = |jailed: bool| {
        let tmp2 = tempfile::tempdir().unwrap();
        let approach = approach(tmp2.path(), &[("probe.py", &probe)]);
        let mut b = bench(30.0);
        if jailed {
            return jailed_run(&machine, &b, tmp.path().join("runs"), &approach, test);
        }
        b.python = None;
        run(&b, &[part!("open", [("test_a.py", test)])], &approach, &json!({}))
    };
    let free = make(false);
    assert!(!free.passed, "the secret is readable without the second sandbox");
    let tight = make(true);
    assert!(tight.passed, "{:?}", tight.case);
}

/// The outcome of one test run under the jail that hides `hidden`.
fn jailed_run(machine: &Arc<Machine>, b: &Bench, hidden: PathBuf, approach: &Path, test: &str) -> TestOutcome {
    let mut jailed = jailed_bench(machine, &hidden);
    jailed.guard = Arc::clone(&b.guard);
    run(&jailed, &[part!("open", [("test_a.py", test)])], approach, &json!({}))
}

// the check of the texts: its time limit, and the reason it gives when it fails

fn shim(dir: &Path, body: &str) -> String {
    let path = dir.join("shim-python");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[test]
fn test_the_check_of_the_texts_runs_isolated_in_a_time_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = bench(30.0);
    b.python = Some(shim(tmp.path(), "sleep 100"));
    let parts = [part!("open", [("test_a.py", &pass_script("{}"))])];
    assert_eq!(check_tests_within(&b, &parts, &base(tmp.path()), 30.0, 0.5),
               vec!["The test files could not be checked: it did not finish in 0.5 s.".to_string()]);
    b.python = Some(shim(tmp.path(), "echo \"$@\" >&2\nexit 1"));
    let problems = check_tests_within(&b, &parts, &base(tmp.path()), 30.0, CHECK_TEXT_S);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].starts_with("The test files could not be checked: -I "), "{problems:?}");
}

#[test]
fn test_a_failing_check_of_the_texts_gives_the_last_line_of_its_stderr() {
    let tmp = tempfile::tempdir().unwrap();
    let mut b = bench(30.0);
    b.python = Some(shim(tmp.path(), "echo 'Traceback (most recent call last):' >&2\n\
                                      echo 'lots of lines' >&2\necho 'ValueError: boom' >&2\nexit 1"));
    let parts = [part!("open", [("test_a.py", &pass_script("{}"))])];
    assert_eq!(check_tests_within(&b, &parts, &base(tmp.path()), 30.0, CHECK_TEXT_S),
               vec!["The test files could not be checked: ValueError: boom.".to_string()]);
}

#[test]
fn test_a_child_that_holds_the_pipes_costs_one_grace_not_two() {
    let tmp = tempfile::tempdir().unwrap();
    let pidfile = tmp.path().join("holder.pid");
    // the child starts its own session, so the group kill does not reach it, and it keeps the pipes open
    let script = format!("import subprocess, sys, pathlib, time\n\
                          p = subprocess.Popen(['sleep', '30'], start_new_session=True)\n\
                          pathlib.Path({:?}).write_text(str(p.pid))\n\
                          time.sleep(30)\n", pidfile.display().to_string());
    let started = Instant::now();
    let out = run(&bench(0.5), &[part!("open", [("test_a.py", script)])], &approach(tmp.path(), &[]), &json!({}));
    let took = started.elapsed();
    if let Some(pid) = fs::read_to_string(&pidfile).ok().and_then(|t| t.trim().parse::<i32>().ok()) {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(!out.passed);
    assert!(took < Duration::from_secs(15), "took {took:?}: more than one grace");
}
