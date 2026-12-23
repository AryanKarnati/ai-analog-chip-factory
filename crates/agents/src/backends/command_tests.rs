use super::*;
use factory_core::contracts::MAKER_SCHEMA;
use factory_core::util::Signal;
use factory_guard::Guard;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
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

#[test]
fn test_command_backend_uses_the_agent_env() {
    let dir = tempdir().unwrap();
    let machine = Machine::here();
    let env: BTreeMap<String, String> = machine.agent_env();
    let script = "import json, os; print(json.dumps(dict(os.environ)))";
    let cfg = command_cfg(None, &["python3", "-c", script]);
    let backend = CommandBackend::new(&cfg, &Settings::default(), Guard::off(), machine);
    let res = backend.run(&cc_call(&dir.path().join("envc"), "maker", 60.0, false, None), None);
    assert!(res.ok, "{:?}", res.error);
    let seen = res.data.unwrap_or_default();
    // the command sees exactly the agent's environment (Python sets nothing more on its own)
    for (key, value) in &env {
        assert_eq!(seen[key.as_str()], *value, "{key}");
    }
}
