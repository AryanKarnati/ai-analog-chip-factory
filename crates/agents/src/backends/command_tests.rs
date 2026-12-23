use super::*;
use factory_core::contracts::MAKER_SCHEMA;
use factory_core::util::Signal;
use factory_guard::{GB, Guard, Kind, Limits, MB, Place};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use tempfile::tempdir;

/// The backend under test, with the real machine and no guard (the guard is only a shell so far).
fn backend(cfg: AgentConfig) -> CommandBackend {
    CommandBackend::new(&cfg, &Settings::default(), Guard::off(), Machine::here())
}

/// A command config for the tests: the argv goes straight to the program (`python3` here).
fn command_cfg(model: Option<&str>, argv: &[&str]) -> AgentConfig {
    AgentConfig {
        command: Some(argv.iter().map(|s| s.to_string()).collect()),
        ..AgentConfig::new("command", model, "other")
    }
}

/// Python's `_cc_call`: a maker of task trace-ops with the maker schema.
fn cc_call(workdir: &Path, role: &str, timeout_s: f64, schema: bool, model: Option<&str>) -> AgentCall {
    let mut call = AgentCall::new(role, "order-1", "trace-ops", "Build the thing.", workdir);
    call.schema = schema.then(|| (*MAKER_SCHEMA).clone());
    call.model = model.map(Into::into);
    call.timeout_s = timeout_s;
    call
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("the file exists")).expect("the file is JSON")
}

#[test]
fn test_command_backend_runs_template_and_parses_last_json() {
    let dir = tempdir().unwrap();
    let script = "import sys, json; print('noise'); print(json.dumps({'first': 1})); print(json.dumps({'last': sys.argv[1]}))";
    let cfg = command_cfg(Some("x"), &["python3", "-c", script, "{prompt_file}"]);
    let workdir = dir.path().join("cmd");
    let res = backend(cfg).run(&cc_call(&workdir, "maker", 60.0, true, None), None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"last": workdir.join("prompt.txt").to_string_lossy()})));
    let prompt = fs::read_to_string(workdir.join("prompt.txt")).unwrap();
    assert!(prompt.starts_with("Build the thing."));
    assert_eq!(read_json(&workdir.join("schema.json")), *MAKER_SCHEMA);
    assert!(fs::read_to_string(workdir.join("transcript.txt")).unwrap().contains("noise"));
}

#[test]
fn test_command_backend_no_json_is_not_ok() {
    let dir = tempdir().unwrap();
    let cfg = command_cfg(Some("x"), &["python3", "-c", "print('hello')"]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("nojson"), "maker", 60.0, true, None), None);
    assert!(!res.ok);
}

#[test]
fn test_command_backend_non_zero_exit_is_not_ok() {
    let dir = tempdir().unwrap();
    let script = "import json, sys; print(json.dumps({'answer': 1})); sys.exit(2)";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("exit2"), "maker", 60.0, false, None), None);
    assert!(!res.ok);
    assert!(
        res.error.as_deref().is_some_and(|e| e.contains("command exit 2")),
        "{:?}",
        res.error
    );
}

#[test]
fn test_command_backend_parses_pretty_printed_multiline_json() {
    let dir = tempdir().unwrap();
    let script = "import json; print('thinking...'); print(json.dumps({'choice': 'x', 'nested': {'a': [1, 2]}}, indent=2))";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("pretty"), "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"choice": "x", "nested": {"a": [1, 2]}})));
}

#[test]
fn test_command_backend_parses_fenced_json_and_takes_the_last_object() {
    let dir = tempdir().unwrap();
    let script = r#"import json
print('first draft:')
print('```json\n' + json.dumps({'choice': 'old'}) + '\n```')
print('final:')
print('```json')
print(json.dumps({'choice': 'new', 'argument': 'a {brace} in text'}, indent=2))
print('```')
"#;
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("fenced"), "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"choice": "new", "argument": "a {brace} in text"})));
}

#[test]
fn test_command_backend_appends_schema_to_the_prompt_file() {
    let dir = tempdir().unwrap();
    let cfg = command_cfg(Some("x"), &["python3", "-c", "print('{}')", "{prompt_file}"]);
    let workdir = dir.path().join("schema");
    let res = backend(cfg).run(&cc_call(&workdir, "maker", 60.0, true, None), None);
    assert!(res.ok, "{:?}", res.error);
    let prompt = fs::read_to_string(workdir.join("prompt.txt")).unwrap();
    assert!(prompt.starts_with("Build the thing."));
    assert!(prompt.contains("Answer with one JSON object matching this schema:\n"));
    assert!(prompt.contains(&py::dumps(&MAKER_SCHEMA)));
}

#[test]
fn test_command_backend_cancel_kills_the_process_group() {
    let dir = tempdir().unwrap();
    let cfg = command_cfg(None, &["python3", "-c", "import time; time.sleep(30)"]);
    let cancel = Arc::new(Signal::new());
    let setter = Arc::clone(&cancel);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        setter.set();
    });
    let mut call = cc_call(&dir.path().join("cmd-cancel"), "maker", 60.0, false, None);
    call.cancel = Some(cancel);
    let t0 = Instant::now();
    let res = backend(cfg).run(&call, None);
    assert!(t0.elapsed().as_secs_f64() < 5.0);
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
}

#[test]
fn test_command_backend_placeholders_expand_workdir_and_model() {
    let dir = tempdir().unwrap();
    let script = "import sys, json; print(json.dumps({'args': sys.argv[1:]}))";
    let cfg = command_cfg(
        Some("m1"),
        &["python3", "-c", script, "{workdir}", "{model}", "{schema_file}"],
    );
    let workdir = dir.path().join("ph");
    let res = backend(cfg).run(&cc_call(&workdir, "maker", 60.0, true, None), None);
    assert!(res.ok, "{:?}", res.error);
    let args = json!([workdir.to_string_lossy(), "m1", workdir.join("schema.json").to_string_lossy()]);
    assert_eq!(res.data, Some(json!({"args": args})));
}

#[test]
fn test_command_backend_away_text_on_failure_is_unavailable() {
    let dir = tempdir().unwrap();
    let script = "import sys; sys.stderr.write('Error: usage limit reached for this key'); sys.exit(2)";
    let cfg = command_cfg(Some("x"), &["python3", "-c", script]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("away"), "maker", 60.0, true, None), None);
    assert!(!res.ok && res.unavailable);
    // the sentence names the program, not Claude
    assert_eq!(res.error.as_deref(), Some("python3's usage limit is reached."));
}

#[test]
fn test_command_backend_plain_failure_is_not_unavailable() {
    let dir = tempdir().unwrap();
    let script = "import sys; sys.stderr.write('boom'); sys.exit(2)";
    let cfg = command_cfg(Some("x"), &["python3", "-c", script]);
    let res = backend(cfg).run(&cc_call(&dir.path().join("plain"), "maker", 60.0, true, None), None);
    assert!(!res.ok && !res.unavailable);
    assert!(
        res.error.as_deref().is_some_and(|e| e.contains("command exit 2")),
        "{:?}",
        res.error
    );
}

/// The environment variables that thread_vars adds for the programs of an agent.
const THREAD_VARS: [&str; 5] = [
    "OMP_NUM_THREADS",
    "OPENBLAS_NUM_THREADS",
    "MKL_NUM_THREADS",
    "NUMEXPR_NUM_THREADS",
    "MALLOC_ARENA_MAX",
];

/// A guard that watches memory (no control groups in the tests) with the given limits.
fn guard(total: u64, per_job: u64) -> Arc<Guard> {
    Guard::new(Limits { total, per_job }, Place::Watch)
}

fn backend_with(cfg: AgentConfig, guard: Arc<Guard>) -> CommandBackend {
    CommandBackend::new(&cfg, &Settings::default(), guard, Machine::here())
}

#[test]
fn test_command_environment_holds_only_what_the_machine_gives() {
    let dir = tempdir().unwrap();
    let machine = Machine::here();
    let env: BTreeMap<String, String> = machine.agent_env();
    let script = "import json, os; print(json.dumps(dict(os.environ)))";
    for role in ["maker", "council"] {
        let cfg = command_cfg(None, &["python3", "-c", script]);
        let backend = CommandBackend::new(&cfg, &Settings::default(), Guard::off(), machine.clone());
        let res = backend.run(&cc_call(&dir.path().join(role), role, 60.0, false, None), None);
        assert!(res.ok, "{:?}", res.error);
        let seen = res.data.unwrap_or_default();
        let seen = seen.as_object().unwrap();
        for (key, value) in &env {
            assert_eq!(seen.get(key).and_then(Value::as_str), Some(value.as_str()), "{key}");
        }
        for key in seen.keys() {
            let from_machine = env.contains_key(key);
            let thread_var = role != "council" && THREAD_VARS.contains(&key.as_str());
            assert!(from_machine || thread_var, "{role}: {key} is not given by the machine");
        }
    }
}

#[test]
fn test_command_backend_empty_model_counts_as_no_model() {
    let dir = tempdir().unwrap();
    let script = "import sys, json; print(json.dumps({'args': sys.argv[1:]}))";
    let cfg = command_cfg(Some("m1"), &["python3", "-c", script, "{model}"]);
    let mut call = cc_call(&dir.path().join("empty-model"), "maker", 60.0, false, None);
    call.model = Some(String::new());
    let res = backend_with(cfg, Guard::off()).run(&call, None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"args": ["m1"]})));
    assert_eq!(res.model.as_deref(), Some("m1"));
}

#[test]
fn test_command_backend_reads_nan_and_infinity_answers() {
    let dir = tempdir().unwrap();
    let script = "print('{\"x\": NaN, \"y\": Infinity, \"z\": 1e400, \"a\": 1}')";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("nan"), "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    let data = res.data.unwrap();
    assert!(data["x"].is_null() && data["y"].is_null() && data["z"].is_null());
    assert_eq!(data["a"], 1);
}

#[test]
fn test_command_backend_nested_too_deep_is_not_taken_from_inside() {
    let dir = tempdir().unwrap();
    // 130 levels: the reader gives up on the outer object, and the {"b": 2} inside it must not be taken
    let script = "print('{\"a\":' * 130 + '{\"b\": 2}' + '}' * 130)";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("deep"), "maker", 60.0, false, None), None);
    assert!(!res.ok);
    assert!(
        res.error
            .as_deref()
            .is_some_and(|e| e.starts_with("no JSON object in command output")),
        "{:?}",
        res.error
    );
}

#[test]
fn test_command_backend_writes_line_ends_as_python_text_mode() {
    let dir = tempdir().unwrap();
    let script = "import sys, json; sys.stdout.buffer.write(b'a\\r\\nb\\rc\\n'); print(json.dumps({'x': 1}))";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let workdir = dir.path().join("crlf");
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&workdir, "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"x": 1})));
    assert_eq!(
        fs::read_to_string(workdir.join("transcript.txt")).unwrap(),
        "a\nb\nc\n{\"x\": 1}\n"
    );
}

#[test]
fn test_command_backend_streams_a_long_output_to_the_transcript() {
    let dir = tempdir().unwrap();
    // 70 MB: more than the 64 MB kept for the answer; the object on the last line is still the answer
    let script = "import sys\nline = 'x' * 999\nfor _ in range(70000): sys.stdout.write(line + '\\n')\nprint('{\"ok\": 1}')";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let workdir = dir.path().join("long");
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&workdir, "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"ok": 1})));
    let size = fs::metadata(workdir.join("transcript.txt")).unwrap().len();
    assert_eq!(size, 70_000 * 1000 + "{\"ok\": 1}\n".len() as u64);
}

#[test]
fn test_command_backend_long_output_without_an_object_at_its_end_says_so() {
    let dir = tempdir().unwrap();
    let script = "import sys\nline = 'x' * 999\nfor _ in range(70000): sys.stdout.write(line + '\\n')";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("long2"), "maker", 60.0, false, None), None);
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some(LONG_OUTPUT));
}

#[test]
fn test_command_backend_has_no_controlling_terminal() {
    let dir = tempdir().unwrap();
    let script = "import json\ntry:\n    open('/dev/tty').close()\n    print(json.dumps({'tty': 'yes'}))\nexcept OSError:\n    print(json.dumps({'tty': 'no'}))";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let t0 = Instant::now();
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("tty"), "maker", 20.0, false, None), None);
    assert!(t0.elapsed().as_secs_f64() < 15.0);
    assert_eq!(res.data, Some(json!({"tty": "no"})), "{:?}", res.error);
}

#[test]
fn test_command_backend_names_the_program_it_could_not_run() {
    let dir = tempdir().unwrap();
    let cfg = command_cfg(None, &["nosuch-cli"]);
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("missing"), "maker", 60.0, false, None), None);
    let error = res.error.unwrap_or_default();
    assert!(error.starts_with("could not run command: "), "{error}");
    assert!(error.ends_with(": 'nosuch-cli'"), "{error}");
}

#[test]
fn test_command_backend_time_limit_stops_the_command() {
    let dir = tempdir().unwrap();
    let cfg = command_cfg(None, &["python3", "-c", "import time; time.sleep(30)"]);
    let t0 = Instant::now();
    let res = backend_with(cfg, Guard::off()).run(&cc_call(&dir.path().join("slow"), "maker", 0.5, false, None), None);
    assert!(t0.elapsed().as_secs_f64() < 10.0);
    assert_eq!(res.error.as_deref(), Some("timed out after 0.5 s"));
}

#[test]
fn test_command_backend_time_limit_starts_after_the_wait_for_memory() {
    let dir = tempdir().unwrap();
    // one agent's share takes the whole total, so the second job waits until the first one is let go
    let guard = guard(512 * MB, GB);
    let holder = guard.start(Kind::Agent, "holder", None, None).expect("the holder starts");
    let cfg = command_cfg(None, &["python3", "-c", "print('{\"ok\": 1}')"]);
    let backend = backend_with(cfg, guard.clone());
    let call = cc_call(&dir.path().join("waited"), "maker", 1.0, false, None);
    let res = thread::scope(|s| {
        let handle = s.spawn(|| backend.run(&call, None));
        thread::sleep(Duration::from_millis(1500));
        drop(holder);
        handle.join().unwrap()
    });
    assert!(res.ok, "{:?}", res.error);
}

#[test]
fn test_command_backend_cancel_during_the_wait_for_memory_gives_a_cancelled_call() {
    let dir = tempdir().unwrap();
    let guard = guard(512 * MB, GB);
    let holder = guard.start(Kind::Agent, "holder", None, None).expect("the holder starts");
    let cfg = command_cfg(None, &["python3", "-c", "print('{\"ok\": 1}')"]);
    let backend = backend_with(cfg, guard.clone());
    let cancel = Arc::new(Signal::new());
    let setter = Arc::clone(&cancel);
    let mut call = cc_call(&dir.path().join("cancel-wait"), "maker", 60.0, false, None);
    call.cancel = Some(cancel);
    let t0 = Instant::now();
    let res = thread::scope(|s| {
        s.spawn(|| {
            thread::sleep(Duration::from_millis(500));
            setter.set();
        });
        backend.run(&call, None)
    });
    drop(holder);
    assert!(t0.elapsed().as_secs_f64() < 5.0);
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
}

#[test]
fn test_command_backend_counts_programs_stopped_for_memory() {
    let dir = tempdir().unwrap();
    // the program keeps growing to 400 MB; its job may use 64 MB, so the program is stopped
    let script = "import time\nblocks = []\nfor i in range(8):\n    b = bytearray(50 * 1024 * 1024)\n    for j in range(0, len(b), 4096): b[j] = 1\n    blocks.append(b)\n    time.sleep(0.3)\nprint('{\"done\": 1}')";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let backend = backend_with(cfg, guard(2 * GB, 64 * MB));
    let res = backend.run(&cc_call(&dir.path().join("hungry"), "maker", 60.0, false, None), None);
    assert!(res.memory_kills >= 1, "kills {}", res.memory_kills);
    assert!(!res.ok || res.data.is_none(), "a stopped program gives no answer");
}

/// The kind of the job that a call runs as, seen on the guard while the command still runs.
fn kind_of_running_job(role: &str) -> String {
    let dir = tempdir().unwrap();
    let guard = guard(2 * GB, GB);
    let cfg = command_cfg(None, &["python3", "-c", "import time; time.sleep(1.5)"]);
    let backend = backend_with(cfg, guard.clone());
    let call = cc_call(&dir.path().join(role), role, 60.0, false, None);
    thread::scope(|s| {
        let handle = s.spawn(|| backend.run(&call, None));
        let t0 = Instant::now();
        let mut kind = String::new();
        while t0.elapsed() < Duration::from_millis(1200) && kind.is_empty() {
            let status = guard.status();
            let running = status["running"].as_array().cloned().unwrap_or_default();
            if let Some(row) = running.iter().find(|r| r["label"] == "trace-ops") {
                kind = row["kind"].as_str().unwrap_or_default().to_string();
            }
            thread::sleep(Duration::from_millis(20));
        }
        handle.join().unwrap();
        kind
    })
}

#[test]
fn test_command_backend_job_is_a_seat_for_the_council_and_an_agent_otherwise() {
    assert_eq!(kind_of_running_job("council"), "seat");
    assert_eq!(kind_of_running_job("maker"), "agent");
    assert_eq!(kind_of_running_job("checker"), "agent");
}

#[test]
fn the_last_whole_object_is_the_answer() {
    let long_garbage = "{\"a\n".repeat(400_000);
    let cases = [
        ("The 5\" wafer: {\"a\": 1} done", Some(json!({"a": 1}))),
        ("a loose { and then\n{\"a\": {\"b\": 2}}\n", Some(json!({"a": {"b": 2}}))),
        ("he said \"{ and\n{\"a\": \"} {\"}\n", Some(json!({"a": "} {"}))),
        ("{\"a\": 1}\n{\"a\": 2, \"files\": [{\"path\": \"x\"},]}", Some(json!({"a": 1}))),
        ("{\"files\": [{\"path\": \"x\"},]}", None),
        ("}}} {\"a\": \"\\\"}\"} {", Some(json!({"a": "\"}"}))),
        ("[{\"a\": 1}, {\"a\": 2}]", Some(json!({"a": 2}))),
        ("", None),
    ];
    for (text, want) in cases {
        assert_eq!(last_json_object(text, false).map(Value::Object), want, "{text}");
    }
    let started = Instant::now();
    let text = format!("{long_garbage}{{\"a\": 3}}\n{long_garbage}");
    assert_eq!(last_json_object(&text, false).map(Value::Object), Some(json!({"a": 3})));
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
}

#[test]
fn of_a_cut_text_only_whole_lines_count() {
    let cut = "\"b\": {\"c\": 1}}\n {\"d\": 2}\n{\"e\": 3}\n x {\"f\": 4}\n";
    assert_eq!(last_json_object(cut, true).map(Value::Object), Some(json!({"e": 3})));
    assert_eq!(last_json_object("{\"a\": 1}", true), None);
}
