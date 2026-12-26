//! Tests for the Claude Code backend. Nothing here calls a real model: the backend runs tests/fake_claude.py, which
//! plays the `claude` command. Each test has its own machine, with the fake's variables in that machine's environment.

use super::*;
use crate::backends::away::{LIMIT_MESSAGE, TextScan};
use crate::backends::{make_backend, thread_count};
use std::process::Command;
use factory_core::Error;
use factory_core::contracts::{MAKER_SCHEMA, Settings};
use factory_guard::{Limits, Place};
use std::collections::BTreeMap;
use std::fs;
use std::sync::Mutex;
use tempfile::TempDir;

/// The folder for temporary files that a test names when it asks only for the settings.
const TEMP: &str = "/tmp/factory-agents/1-test";

/// The folders that the sandbox shuts for every agent, besides the denied ones.
fn always_shut() -> Vec<String> {
    vec!["/run".into(), "/tmp/factory-agents".into(), claude_temp().display().to_string()]
}

fn shut_with(denied: &[&Path]) -> Vec<String> {
    denied.iter().map(|p| p.display().to_string()).chain(always_shut()).collect()
}

fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fake_claude.py").canonicalize().expect("tests/fake_claude.py")
}

/// A folder of its own with a machine in it. The machine's environment: PATH, the fake program and its log, and `vars`.
struct Rig {
    dir: TempDir,
    machine: Arc<Machine>,
    log: PathBuf,
}

impl Rig {
    fn new(vars: &[(&str, &str)]) -> Rig {
        Rig::build(tempfile::tempdir().expect("a temp folder"), vars, |_| {})
    }

    /// `setup` runs on the home folder before the machine looks at it.
    fn build(dir: TempDir, vars: &[(&str, &str)], setup: impl FnOnce(&Path)) -> Rig {
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("home");
        setup(&home);
        let log = dir.path().join("fake-log.jsonl");
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap_or_default());
        env.insert("CLAUDE_CODE_BIN".to_string(), fake_claude().display().to_string());
        env.insert("FAKE_CLAUDE_LOG".to_string(), log.display().to_string());
        for (name, value) in vars {
            env.insert(name.to_string(), value.to_string());
        }
        let machine = Arc::new(Machine::new(dir.path().join("root"), home, env));
        Rig { dir, machine, log }
    }

    fn backend(&self, sandbox: &str) -> ClaudeCodeBackend {
        let cfg = AgentConfig::new("claude-code", None, "anthropic");
        ClaudeCodeBackend::new(&cfg, &settings(sandbox, &[]), Guard::off(), self.machine.clone())
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn entries(&self) -> Vec<Value> {
        let text = fs::read_to_string(&self.log).unwrap_or_default();
        text.lines().map(|line| serde_json::from_str(line).expect("a log line")).collect()
    }

    fn last(&self) -> Value {
        self.entries().pop().expect("the fake program logged a call")
    }
}

fn settings(sandbox: &str, domains: &[&str]) -> Settings {
    Settings {
        sandbox: sandbox.into(),
        sandbox_domains: domains.iter().map(|d| d.to_string()).collect(),
        dryrun_speed: 0.001,
        ..Settings::default()
    }
}

fn cc_call(workdir: &Path, role: &str, timeout_s: f64, schema: bool, model: Option<&str>, budget: Option<f64>) -> AgentCall {
    let mut call = AgentCall::new(role, "order-1", "trace-ops", "Build the thing.", workdir);
    call.schema = schema.then(|| MAKER_SCHEMA.clone());
    call.model = model.map(String::from);
    call.timeout_s = timeout_s;
    call.max_budget_usd = budget;
    call
}

fn maker(workdir: &Path) -> AgentCall {
    cc_call(workdir, "maker", 60.0, true, None, None)
}

fn argv_of(entry: &Value) -> Vec<String> {
    entry["argv"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
}

/// The word after `flag` on a command line.
fn after<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).map(String::as_str)
}

fn gone(pid: i64) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

/// A folder of tool programs (empty files) with a python3 link, as the only PATH: the tools the machine may find.
fn path_with(dir: &Path, tools: &[&str]) -> String {
    let bin = dir.join("tools");
    fs::create_dir_all(&bin).expect("tools folder");
    let python = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|d| Path::new(d).join("python3"))
        .find(|p| p.is_file())
        .expect("python3 on this computer");
    std::os::unix::fs::symlink(python, bin.join("python3")).expect("python3 link");
    for tool in tools {
        let path = bin.join(tool);
        fs::write(&path, "").expect("tool file");
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("tool mode");
    }
    bin.display().to_string()
}

fn run_with(rig: &Rig, call: &AgentCall, mode: &str) -> AgentResult {
    rig.backend(mode).run(call, None)
}

// ───────────────────────── the command line and the process ─────────────────────────

#[test]
fn test_claude_code_ok_mode() {
    let rig = Rig::new(&[
        ("FAKE_CLAUDE_MODE", "ok"),
        ("FAKE_CLAUDE_OUTPUT", r#"{"summary": "made it", "numbers": []}"#),
    ]);
    let workdir = rig.folder("work");
    let seen = Mutex::new(Vec::new());
    let listen = |text: &str| seen.lock().expect("lock").push(text.to_string());
    let mut cfg = AgentConfig::new("claude-code", Some("opus"), "anthropic");
    cfg.effort = Some("high".into());
    let backend = ClaudeCodeBackend::new(&cfg, &settings("auto", &[]), Guard::off(), rig.machine.clone());
    let res = backend.run(&cc_call(&workdir, "maker", 60.0, true, None, Some(1.5)), Some(&listen));

    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"summary": "made it", "numbers": []})));
    assert_eq!(res.text, "done");
    assert!((res.cost_usd - 0.0123).abs() < 1e-9);
    assert_eq!(res.model.as_deref(), Some("claude-opus-5-5"));
    assert!(res.duration_s >= 0.0);

    // argv and cwd
    let entry = rig.last();
    let argv = argv_of(&entry);
    assert_eq!(
        Path::new(entry["cwd"].as_str().expect("cwd")).canonicalize().expect("cwd"),
        workdir.canonicalize().expect("workdir")
    );
    assert_eq!(argv[0], "-p");
    for (flag, value) in [
        ("--output-format", "stream-json"),
        ("--model", "opus"),
        ("--permission-mode", "dontAsk"),
        ("--tools", "Bash,Read,Write,Edit,Glob,Grep"),
        ("--max-budget-usd", "1.50"),
        ("--effort", "high"),
    ] {
        assert_eq!(after(&argv, flag), Some(value), "{flag}");
    }
    assert!(argv.iter().any(|a| a == "--verbose") && argv.iter().any(|a| a == "--safe-mode"));
    assert!(argv.iter().any(|a| a == "--no-session-persistence"));
    assert!(!argv.iter().any(|a| a == "bypassPermissions"));
    let schema: Value = serde_json::from_str(after(&argv, "--json-schema").expect("schema")).expect("schema JSON");
    assert_eq!(schema, *MAKER_SCHEMA);

    // transcript holds every line, on_event got readable lines
    let transcript = workdir.join("transcript.jsonl");
    let lines = fs::read_to_string(&transcript).expect("transcript");
    let lines: Vec<&str> = lines.lines().collect();
    assert_eq!(lines.len(), 3, "init, assistant, result");
    let last: Value = serde_json::from_str(lines[2]).expect("JSON");
    assert_eq!(last["type"], "result");
    assert_eq!(res.transcript_path.as_deref(), Some(transcript.to_str().expect("utf-8 path")));
    let seen = seen.into_inner().expect("lock");
    assert!(seen.iter().any(|s| s.starts_with("Bash: ") && s.contains("ls outputs")));
    assert!(seen.iter().any(|s| s == "Listing the outputs folder."));
}

#[test]
fn test_claude_code_model_override_and_roles_tools() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", Some("sonnet"), "anthropic"),
        &settings("auto", &[]),
        Guard::off(),
        rig.machine.clone(),
    );
    backend.run(&cc_call(&rig.folder("m"), "maker", 60.0, true, Some("haiku"), None), None);
    backend.run(&cc_call(&rig.folder("r"), "redteam", 60.0, true, None, None), None);
    backend.run(&cc_call(&rig.folder("c"), "council", 60.0, true, None, None), None);
    let entries = rig.entries();
    let argvs: Vec<Vec<String>> = entries.iter().map(argv_of).collect();
    assert_eq!(after(&argvs[0], "--model"), Some("haiku"));
    assert_eq!(after(&argvs[1], "--tools"), Some("Read,Glob,Grep"));
    assert_eq!(after(&argvs[2], "--tools"), Some(""));
    assert!(!argvs[0].iter().any(|a| a == "--max-budget-usd"));
    assert!(!argvs[0].iter().any(|a| a == "--effort"));
    // the allow rules per role (DESIGN §5.5 K)
    let maker_edit = format!("Edit(/{}/**)", rig.folder("m").canonicalize().expect("folder").display());
    assert_eq!(entries[0]["settings"]["permissions"]["allow"], json!(["Bash", "Read", "Glob", "Grep", maker_edit]));
    assert_eq!(entries[1]["settings"]["permissions"]["allow"], json!(["Read", "Glob", "Grep"]));
    assert_eq!(entries[2]["settings"]["permissions"]["allow"], json!([]));
}

#[test]
fn test_claude_code_checker_is_allowed_to_write_only_its_folder() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let workdir = rig.folder("checker-folder");
    run_with(&rig, &cc_call(&workdir, "checker", 60.0, true, None, None), "auto");
    let entry = rig.last();
    let edit = format!("Edit(/{}/**)", workdir.canonicalize().expect("folder").display());
    assert_eq!(entry["settings"]["permissions"]["allow"], json!(["Bash", "Read", "Glob", "Grep", edit]));
    assert_eq!(after(&argv_of(&entry), "--tools"), Some("Bash,Read,Write,Edit,Glob,Grep"));
}

#[test]
fn test_web_tools_only_for_web_calls_of_web_roles() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let backend = rig.backend("auto");
    let tools = |entry: &Value| after(&argv_of(entry), "--tools").expect("tools").to_string();

    let mut web_maker = maker(&rig.folder("wm"));
    web_maker.web = true;
    backend.run(&web_maker, None);
    let entry = rig.last();
    assert_eq!(tools(&entry), "Bash,Read,Write,Edit,Glob,Grep,WebSearch,WebFetch");
    let allow = entry["settings"]["permissions"]["allow"].as_array().expect("allow").clone();
    assert_eq!(allow[allow.len() - 2..], [json!("WebSearch"), json!("WebFetch")]);

    let mut web_red = cc_call(&rig.folder("wr"), "redteam", 60.0, true, None, None);
    web_red.web = true;
    backend.run(&web_red, None);
    assert_eq!(tools(&rig.last()), "Read,Glob,Grep,WebSearch,WebFetch");

    let mut web_council = cc_call(&rig.folder("wc"), "council", 60.0, true, None, None);
    web_council.web = true;
    backend.run(&web_council, None);
    let entry = rig.last();
    assert_eq!(tools(&entry), "");
    assert_eq!(entry["settings"]["permissions"]["allow"], json!([]));

    backend.run(&maker(&rig.folder("pm")), None);
    let entry = rig.last();
    assert!(!entry.to_string().contains("WebSearch"));
}

#[test]
fn test_claude_code_gets_its_process_env_from_machine() {
    // FAKE_CLAUDE_OUTPUT is in the machine's environment only: the answer shows the process got that environment.
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok"), ("FAKE_CLAUDE_OUTPUT", r#"{"from": "machine"}"#)]);
    let res = run_with(&rig, &maker(&rig.folder("envcheck")), "auto");
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"from": "machine"})));
}

#[test]
fn test_claude_code_error_mode() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "error")]);
    let res = run_with(&rig, &maker(&rig.folder("err")), "auto");
    assert!(!res.ok);
    assert!(res.error.as_deref().is_some_and(|e| e.contains("fake failure")), "{:?}", res.error);
    assert!((res.cost_usd - 0.004).abs() < 1e-9);
}

#[test]
fn test_claude_code_noresult_mode() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "noresult")]);
    let res = run_with(&rig, &maker(&rig.folder("nores")), "auto");
    assert!(!res.ok);
    assert!(
        res.error.as_deref().is_some_and(|e| e.contains("fake claude: something went wrong before any result")),
        "{:?}",
        res.error
    );
}

#[test]
fn test_claude_code_missing_structured_output() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok"), ("FAKE_CLAUDE_OUTPUT", r#""just a string""#)]);
    let res = run_with(&rig, &maker(&rig.folder("nostruct")), "auto");
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("no structured output"));
}

#[test]
fn test_claude_code_timeout_kills_process() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "sleep")]);
    let t0 = Instant::now();
    let res = run_with(&rig, &cc_call(&rig.folder("sleepy"), "maker", 1.0, true, None, None), "auto");
    let elapsed = t0.elapsed();
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("timed out after 1 s"));
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    let pid = rig.last()["pid"].as_i64().expect("pid");
    assert!(gone(pid));
}

#[test]
fn test_claude_code_missing_cli_is_unavailable() {
    let rig = Rig::new(&[("CLAUDE_CODE_BIN", "/no/such/claude-for-the-factory-tests")]);
    let res = run_with(&rig, &maker(&rig.folder("missing")), "auto");
    assert!(!res.ok);
    assert!(res.unavailable);
    assert_eq!(res.error.as_deref(), Some("Claude Code is not installed."));
}

// ───────────────────────── the service being away (DESIGN §5.5 E) ─────────────────────────

#[test]
fn test_rate_limit_rejected_is_unavailable_with_retry_time() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "limit")]);
    let res = run_with(&rig, &maker(&rig.folder("limit")), "auto");
    assert!(!res.ok && res.unavailable);
    assert_eq!(res.error.as_deref(), Some("Claude's usage limit is reached."));
    assert_eq!(res.retry_at, Some(1900000000.0));
    assert!((res.cost_usd - 0.002).abs() < 1e-9, "cost is still reported for a failed call");
}

#[test]
fn test_overloaded_status_is_unavailable_without_retry_time() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "overloaded")]);
    let res = run_with(&rig, &maker(&rig.folder("busy")), "auto");
    assert!(res.unavailable && res.retry_at.is_none());
    assert_eq!(res.error.as_deref(), Some("Claude is overloaded right now."));
}

#[test]
fn test_ordinary_api_error_is_a_failed_try_not_away() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "apierr")]);
    let res = run_with(&rig, &maker(&rig.folder("apierr")), "auto");
    assert!(!res.ok && !res.unavailable);
    assert!(res.error.as_deref().is_some_and(|e| e.contains("bad request")), "{:?}", res.error);
}

#[test]
fn test_budget_stop_is_not_away_even_with_limit_text() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "budget")]);
    let res = run_with(&rig, &maker(&rig.folder("budget")), "auto");
    assert!(!res.ok && !res.unavailable);
    assert!((res.cost_usd - 0.5).abs() < 1e-9);
}

#[test]
fn test_allowed_rate_limit_warning_on_a_success_is_never_unavailable() {
    let rig = Rig::new(&[
        ("FAKE_CLAUDE_MODE", "warning"),
        ("FAKE_CLAUDE_OUTPUT", r#"{"summary": "fine", "numbers": []}"#),
    ]);
    let res = run_with(&rig, &maker(&rig.folder("warn")), "auto");
    assert!(res.ok && !res.unavailable);
}

#[test]
fn test_login_failure_without_a_result_is_unavailable() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "login")]);
    let res = run_with(&rig, &maker(&rig.folder("login")), "auto");
    assert!(!res.ok && res.unavailable);
    assert_eq!(res.error.as_deref(), Some("Claude Code is not logged in. Run `claude` once and log in."));
}

#[test]
fn test_plain_failures_keep_their_old_errors() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "error")]);
    let res = run_with(&rig, &maker(&rig.folder("plainerr")), "auto");
    assert!(!res.unavailable);
    assert!(res.error.as_deref().is_some_and(|e| e.contains("fake failure")));

    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "noresult")]);
    let res = run_with(&rig, &maker(&rig.folder("plainnores")), "auto");
    assert!(!res.unavailable);
}

#[test]
fn test_timeout_and_cancel_are_not_away() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "sleep")]);
    let res = run_with(&rig, &cc_call(&rig.folder("slow"), "maker", 1.0, true, None, None), "auto");
    assert!(!res.unavailable);
    assert_eq!(res.error.as_deref(), Some("timed out after 1 s"));
}

// ───────────────────────── budget, listeners, cancel, grandchildren ─────────────────────────

#[test]
fn test_claude_code_budget_is_clamped_to_one_cent() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let res = run_with(&rig, &cc_call(&rig.folder("clamp"), "maker", 60.0, true, None, Some(0.001)), "auto");
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(after(&argv_of(&rig.last()), "--max-budget-usd"), Some("0.01"));
}

#[test]
fn test_claude_code_on_event_raising_does_not_leave_the_process_running() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "sleep")]);
    let boom = |_: &str| panic!("listener exploded");
    let res = rig.backend("auto").run(&cc_call(&rig.folder("boom"), "maker", 1.0, true, None, None), Some(&boom));
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("timed out after 1 s"));
    let pid = rig.last()["pid"].as_i64().expect("pid");
    assert!(gone(pid));
}

#[test]
fn test_claude_code_cancel_stops_the_process_quickly() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "sleep")]);
    let cancel = Arc::new(Signal::new());
    let started_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let watcher = {
        let (cancel, started_at, log) = (cancel.clone(), started_at.clone(), rig.log.clone());
        std::thread::spawn(move || {
            let give_up = Instant::now() + Duration::from_secs(20); // on a busy computer the program starts late
            while started_at.lock().expect("lock").is_none() && Instant::now() < give_up {
                if fs::read_to_string(&log).is_ok_and(|text| text.ends_with('\n')) {
                    *started_at.lock().expect("lock") = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            cancel.set();
        })
    };
    let mut call = cc_call(&rig.folder("cancel"), "maker", 30.0, true, None, None);
    call.cancel = Some(cancel);
    let res = run_with(&rig, &call, "auto");
    watcher.join().expect("watcher");
    let at = started_at.lock().expect("lock").expect("the fake program never started");
    let elapsed = at.elapsed();
    assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
    let pid = rig.last()["pid"].as_i64().expect("pid");
    assert!(gone(pid));
}

#[test]
fn test_claude_code_grandchild_holding_stdout_does_not_hang() {
    let rig = Rig::new(&[
        ("FAKE_CLAUDE_MODE", "grandchild"),
        ("FAKE_CLAUDE_OUTPUT", r#"{"summary": "left behind", "numbers": []}"#),
    ]);
    let t0 = Instant::now();
    let res = run_with(&rig, &cc_call(&rig.folder("grand"), "maker", 20.0, true, None, None), "auto");
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(res.data, Some(json!({"summary": "left behind", "numbers": []})));
}

#[test]
fn test_claude_code_memory_stop_needs_claude_code_itself_stopped() {
    // Claude Code itself was killed (signal 9) and a program of the job was stopped for memory: the memory message.
    let killed = Command::new("sh").args(["-c", "kill -9 $$"]).status().expect("sh");
    let mut scan = TextScan::default();
    scan.feed("Not logged in");
    let sup = Supervised {
        result_event: None,
        last_rate: None,
        status: Some(killed),
        stderr: "Not logged in".into(),
        scan,
        cancelled: false,
        timed_out: false,
    };
    let res = no_result(&sup, 2, 3 * GB, 1.0, "t");
    assert!(!res.ok && !res.unavailable);
    assert_eq!(
        res.error.as_deref(),
        Some("Claude Code was stopped: the agent and its programs used more than 3.0 GB of memory.")
    );
    // Claude Code exited on its own: the kills are not its doing, so the away rules decide (login here).
    let own = Command::new("sh").args(["-c", "exit 1"]).status().expect("sh");
    let sup = Supervised { status: Some(own), ..sup };
    let res = no_result(&sup, 2, 3 * GB, 1.0, "t");
    assert!(res.unavailable);
    assert_eq!(res.error.as_deref(), Some("Claude Code is not logged in. Run `claude` once and log in."));
}

#[test]
fn test_claude_code_usage_limit_after_an_agent_script_was_stopped_is_away() {
    // An agent's script was stopped for memory earlier; Claude Code then ends with a usage limit: that is away.
    let mut scan = TextScan::default();
    scan.feed("You've hit your usage limit");
    let sup = Supervised {
        result_event: Some(json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                                  "result": "You've hit your usage limit", "api_error_status": 429})),
        last_rate: None,
        status: None,
        stderr: String::new(),
        scan,
        cancelled: false,
        timed_out: false,
    };
    let res = settle(&maker(Path::new("/tmp/x")), &sup, 1, 3 * GB, 1.0, "t");
    assert!(!res.ok && res.unavailable);
    assert_eq!(res.error.as_deref(), Some("Claude's usage limit is reached."));
    assert_eq!(res.memory_kills, 0, "settle does not set the kills: the caller does");
    // and with the program gone without a result, the limit text in stderr is away too
    let sup = Supervised { result_event: None, stderr: "usage limit reached".into(), status: None,
                           scan: { let mut s = TextScan::default(); s.feed("usage limit reached"); s }, ..sup };
    let res = settle(&maker(Path::new("/tmp/x")), &sup, 1, 3 * GB, 1.0, "t");
    assert!(res.unavailable, "{:?}", res.error);
}

#[test]
fn test_away_rules_see_all_of_stderr_as_it_is_read() {
    // The limit text comes first, then far more than the 64 KB kept for the message.
    let side = parking_lot::Mutex::new(StderrSide::default());
    let text = format!("usage limit reached\n{}", "x".repeat(200 * 1024));
    let mut dec = Decoder::default();
    for piece in text.as_bytes().chunks(777) {
        add_stderr(&side, &dec.push(piece));
    }
    add_stderr(&side, &dec.finish());
    let side = side.lock();
    assert!(side.tail.len() <= STDERR_KEEP);
    assert_eq!(side.scan.message(), Some(LIMIT_MESSAGE));
}

#[test]
fn test_decoder_lone_cr_ends_a_line_and_crlf_is_one_line_end() {
    let mut dec = Decoder::default();
    let mut text = dec.push(b"a\rb\r\nc");
    text.push_str(&dec.push(b"\nd\r"));
    text.push_str(&dec.finish());
    assert_eq!(text, "a\nb\nc\nd\n");
}

#[test]
fn test_decoder_keeps_a_character_cut_by_a_read() {
    let mut dec = Decoder::default();
    let bytes = "é!".as_bytes(); // two bytes for the é
    let mut text = dec.push(&bytes[..1]);
    text.push_str(&dec.push(&bytes[1..]));
    text.push_str(&dec.finish());
    assert_eq!(text, "é!");
}

#[test]
fn test_python_float_rules_for_cost_and_reset_time() {
    assert_eq!(parse_py_float(" 1_000.5 "), Some(1000.5));
    assert_eq!(parse_py_float("1__0"), None);
    assert_eq!(parse_py_float("_1"), None);
    assert!(parse_py_float("nan").is_some_and(f64::is_nan));
    assert_eq!(parse_py_float("inf"), Some(f64::INFINITY));
    assert_eq!(py_float(&json!(true)), Some(1.0));
    assert_eq!(py_float(&json!(null)), None);
    let rate = |at: Value| json!({"status": "rejected", "resetsAt": at});
    assert_eq!(retry_at(Some(&rate(json!("1_900_000_000")))), Some(1900000000.0));
    assert_eq!(retry_at(Some(&rate(json!("inf")))), None, "a time that is not finite counts as none");
    assert_eq!(retry_at(Some(&rate(json!("nan")))), None);
    assert_eq!(retry_at(Some(&rate(json!(null)))), None);
}

#[test]
fn test_claude_code_text_costs_and_bool_costs_are_read_as_python_reads_them() {
    let event = json!({"type": "result", "subtype": "success", "is_error": false, "result": "done",
                       "total_cost_usd": "0.25", "structured_output": {"a": 1}});
    let sup = Supervised { result_event: None, last_rate: None, status: None, stderr: String::new(),
                           scan: TextScan::default(), cancelled: false, timed_out: false };
    let res = result_of(&maker(Path::new("/tmp/x")), &event, 1.0, "t", &sup);
    assert!(res.ok, "{:?}", res.error);
    assert!((res.cost_usd - 0.25).abs() < 1e-12);
}

#[test]
fn test_claude_code_empty_schema_sends_no_json_schema() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let mut call = maker(&rig.folder("empty-schema"));
    call.schema = Some(json!({}));
    let backend = rig.backend("auto");
    let argv = backend.argv("claude", &call, "/s.json");
    assert!(!argv.iter().any(|a| a == "--json-schema"));
}

#[test]
fn test_claude_code_empty_cli_name_is_not_installed() {
    let rig = Rig::new(&[("CLAUDE_CODE_BIN", "")]);
    let res = run_with(&rig, &maker(&rig.folder("empty-bin")), "auto");
    assert!(res.unavailable);
    assert_eq!(res.error.as_deref(), Some(NOT_INSTALLED));
}

// ───────────────────────── dispatch ─────────────────────────

#[test]
fn test_make_backend_dispatch() {
    let rig = Rig::new(&[]);
    let guard = Guard::off();
    let s = settings("auto", &[]);
    let dry = make_backend(&AgentConfig::new("dryrun", None, "fam-x"), &s, &guard, &rig.machine).expect("dryrun");
    assert_eq!(dry.name(), "dryrun");
    assert_eq!(dry.family(), "fam-x");
    let cc = make_backend(&AgentConfig::new("claude-code", None, "anthropic"), &s, &guard, &rig.machine).expect("cc");
    assert_eq!(cc.name(), "claude-code");
    let mut cmd_cfg = AgentConfig::new("command", Some("x"), "other");
    cmd_cfg.command = Some(vec!["true".into()]);
    let cmd = make_backend(&cmd_cfg, &s, &guard, &rig.machine).expect("command");
    assert_eq!(cmd.name(), "command");
}

#[test]
fn test_make_backend_unknown_type_raises() {
    let rig = Rig::new(&[]);
    let err = make_backend(&AgentConfig::new("telepathy", None, "x"), &settings("auto", &[]), &Guard::off(), &rig.machine)
        .err()
        .expect("an unknown type is an error");
    match err {
        Error::Invalid(text) => {
            assert_eq!(text, "unknown agent backend type 'telepathy' (expected dryrun, claude-code or command)")
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn test_thread_count_shares_the_cores_between_the_jobs_that_fit() {
    let limits = Limits { total: 6 * GB, per_job: 3 * GB }; // four half-shares fit
    assert_eq!(thread_count(8, limits), 2);
    assert_eq!(thread_count(2, limits), 1);
    assert_eq!(thread_count(64, limits), 16);
}

#[test]
fn test_thread_count_without_limits_is_a_quarter_of_the_cores() {
    let none = Limits { total: 0, per_job: 0 };
    assert_eq!(thread_count(8, none), 2);
    assert_eq!(thread_count(2, none), 1);
    assert_eq!(thread_count(1, none), 1);
}

#[test]
fn test_thread_vars_name_the_thread_pools_and_the_allocator() {
    let names: Vec<&str> = crate::backends::thread_vars(&Guard::off()).iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        ["OMP_NUM_THREADS", "OPENBLAS_NUM_THREADS", "MKL_NUM_THREADS", "NUMEXPR_NUM_THREADS", "MALLOC_ARENA_MAX"]
    );
}

// ───────────────────────── sandbox and deny rules ─────────────────────────

#[test]
fn test_sandbox_available_needs_both_programs() {
    // Without bubblewrap or socat the machine says no. With both present it starts a sandbox to be sure: the machine's
    // own tests cover that, since a fake program cannot pass that check.
    let tools = tempfile::tempdir().expect("tools folder");
    let only_bwrap = path_with(tools.path(), &["bwrap"]);
    let rig = Rig::new(&[("PATH", &only_bwrap)]);
    assert!(!rig.machine.sandbox_available());
    let none = tempfile::tempdir().expect("tools folder");
    let rig = Rig::new(&[("PATH", &path_with(none.path(), &[]))]);
    assert!(!rig.machine.sandbox_available());
}

#[test]
fn test_deny_rules_for_folders_and_files() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let db = rig.folder("factory.sqlite");
    fs::write(&db, "").expect("db file"); // an existing file: rules on itself only
    let later = rig.folder("later"); // a folder made after the call starts: folder rules too
    let mut call = maker(&rig.folder("work"));
    call.deny_paths = [&folder, &db, &later].map(|p| p.display().to_string()).to_vec();
    let res = run_with(&rig, &call, "off");
    assert!(res.ok, "{:?}", res.error);

    let f = folder.canonicalize().expect("folder");
    let d = db.canonicalize().expect("db");
    let l = realpath(&later);
    let work = rig.folder("work").canonicalize().expect("work");
    assert_eq!(
        rig.last()["settings"],
        json!({"permissions": {
            "allow": ["Bash", "Read", "Glob", "Grep", format!("Edit(/{}/**)", work.display())],
            "deny": [
                format!("Read(/{})", f.display()), format!("Edit(/{})", f.display()),
                format!("Read(/{}/**)", f.display()), format!("Edit(/{}/**)", f.display()),
                format!("Read(/{})", d.display()), format!("Edit(/{})", d.display()),
                format!("Read(/{})", l.display()), format!("Edit(/{})", l.display()),
                format!("Read(/{}/**)", l.display()), format!("Edit(/{}/**)", l.display()),
            ]}})
    );
}

#[test]
fn test_settings_go_to_a_private_temp_file_that_is_deleted_after_the_call() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let workdir = rig.folder("work");
    let mut call = maker(&workdir);
    call.deny_paths = vec![folder.display().to_string()];
    assert!(run_with(&rig, &call, "off").ok);

    let entry = rig.last();
    let argv = argv_of(&entry);
    let path = PathBuf::from(after(&argv, "--settings").expect("settings flag"));
    assert!(path.is_absolute() && path.extension().is_some_and(|e| e == "json"));
    assert!(path.file_name().expect("name").to_string_lossy().starts_with("factory-claude-settings-"));
    assert!(!path.starts_with(workdir.canonicalize().unwrap_or(workdir.clone())), "never in the call's folder");
    assert_eq!(entry["settings_mode"], "0o600");
    assert!(!argv.join(" ").contains("permissions"), "the JSON is not in argv");
    assert!(!path.exists(), "the file is deleted when the call ends");
    let stray = fs::read_dir(&workdir)
        .expect("the call's folder")
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("factory-claude-settings-"));
    assert!(!stray);
}

#[test]
fn test_settings_file_is_deleted_when_the_call_fails() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "error")]);
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let mut call = maker(&rig.folder("work"));
    call.deny_paths = vec![folder.display().to_string()];
    assert!(!run_with(&rig, &call, "off").ok);
    let entry = rig.last();
    assert!(!entry["settings"]["permissions"]["deny"].as_array().expect("deny").is_empty());
    let argv = argv_of(&entry);
    let path = after(&argv, "--settings").expect("settings flag");
    assert!(!Path::new(path).exists());
}

#[test]
fn test_settings_flag_is_always_sent_with_the_allow_rules() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let res = run_with(&rig, &maker(&rig.folder("bare")), "auto");
    assert!(res.ok, "{:?}", res.error);
    let bare = rig.folder("bare").canonicalize().expect("folder");
    assert_eq!(
        rig.last()["settings"],
        json!({"permissions": {
            "allow": ["Bash", "Read", "Glob", "Grep", format!("Edit(/{}/**)", bare.display())],
            "deny": []}})
    );
}

#[test]
fn test_auto_adds_the_sandbox_block_when_bwrap_and_socat_exist() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let mut call = maker(&rig.folder("work"));
    call.deny_paths = vec![folder.display().to_string()];
    let s = settings("auto", &["pypi.org"]);
    let sent = settings_for(&call, &s.sandbox_domains, &rig.machine, Some(Path::new(TEMP)));
    let f = folder.canonicalize().expect("folder");
    let work = rig.folder("work").canonicalize().unwrap_or(rig.folder("work"));
    assert_eq!(
        sent,
        json!({
            "permissions": {
                "allow": ["Bash", "Read", "Glob", "Grep", format!("Edit(/{}/**)", work.display())],
                "deny": [
                    format!("Read(/{})", f.display()), format!("Edit(/{})", f.display()),
                    format!("Read(/{}/**)", f.display()), format!("Edit(/{}/**)", f.display()),
                ],
                "blockReadsOutsideWorkingDirectories": true,
            },
            "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": false,
                "failIfUnavailable": true,
                "filesystem": {"denyRead": shut_with(&[&f]), "allowRead": [TEMP]},
                "network": {"allowedDomains": ["pypi.org"]},
            },
        })
    );
}

#[test]
fn test_auto_without_bwrap_sends_deny_rules_only() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]); // no bubblewrap on this PATH
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let mut call = maker(&rig.folder("work"));
    call.deny_paths = vec![folder.display().to_string()];
    assert!(run_with(&rig, &call, "auto").ok);
    let sent = rig.last()["settings"].clone();
    assert!(sent.get("sandbox").is_none() && sent["permissions"].get("blockReadsOutsideWorkingDirectories").is_none());
    assert!(sent["permissions"]["deny"][0].as_str().expect("rule").starts_with("Read(//"));
}

#[test]
fn test_in_the_sandbox_reading_is_an_allow_list() {
    // DESIGN.md §5.5 K: besides its folder an agent's shell reads only what the call names, also through a link.
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let (kit, link) = (rig.folder("kit"), rig.folder("link"));
    fs::create_dir_all(&kit).expect("kit");
    std::os::unix::fs::symlink(&kit, &link).expect("link");
    let mut call = maker(&rig.folder("work"));
    call.read_paths = vec![kit.display().to_string(), link.display().to_string()];
    let sent = settings_for(&call, &[], &rig.machine, Some(Path::new(TEMP)));
    let kit_abs = kit.canonicalize().expect("kit");
    let bin = rig.machine.agent_bin().display().to_string();
    let named = [kit.display().to_string(), link.display().to_string(), kit_abs.display().to_string(), bin, TEMP.into()];
    let allowed = unique(named);
    assert_eq!(sent["permissions"]["blockReadsOutsideWorkingDirectories"], json!(true));
    assert_eq!(sent["sandbox"]["filesystem"], json!({"denyRead": always_shut(), "allowRead": allowed}));
    // a kit on a drive under /run stays readable: a denied folder would hide it for good
    call.read_paths = vec!["/run/media/disk/kit".into()];
    let sent = settings_for(&call, &[], &rig.machine, Some(Path::new(TEMP)));
    assert_eq!(sent["sandbox"]["filesystem"]["denyRead"], json!(always_shut()[1..]));
}

#[test]
fn test_off_never_sends_the_sandbox_block() {
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok")]);
    let mut call = maker(&rig.folder("off"));
    call.deny_paths = vec![rig.folder("x.sqlite").display().to_string()];
    let res = run_with(&rig, &call, "off");
    assert!(res.ok, "{:?}", res.error);
    assert!(rig.last()["settings"].get("sandbox").is_none());
    let sent = settings_for(&call, &[], &rig.machine, None);
    assert!(sent.get("sandbox").is_none());
}

#[test]
fn test_required_with_missing_programs_fails_without_starting_the_cli() {
    let tools = tempfile::tempdir().expect("tools folder");
    let no_sandbox = path_with(tools.path(), &[]);
    let rig = Rig::new(&[("FAKE_CLAUDE_MODE", "ok"), ("PATH", &no_sandbox)]);
    let mut call = maker(&rig.folder("req"));
    call.deny_paths = vec![rig.folder("x.sqlite").display().to_string()];
    let res = run_with(&rig, &call, "required");
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("The sandbox is required but bubblewrap and socat are not installed."));
    assert_eq!(res.error.as_deref(), Some(SANDBOX_MISSING));
    assert!(!rig.log.exists(), "the fake CLI never ran: no log line was written");
}

#[test]
fn test_required_with_programs_present_sends_the_sandbox() {
    let rig = Rig::new(&[]);
    let call = maker(&rig.folder("req-ok"));
    let sent = settings_for(&call, &[], &rig.machine, Some(Path::new(TEMP)));
    assert_eq!(sent["sandbox"]["failIfUnavailable"], json!(true));
}

#[test]
fn test_secret_paths_join_the_deny_rules_and_the_sandbox_denial() {
    let rig = Rig::build(tempfile::tempdir().expect("a temp folder"), &[("FAKE_CLAUDE_MODE", "ok")], |home| {
        fs::create_dir_all(home.join(".ssh")).expect("secret folder");
    });
    let folder = rig.folder("checker");
    fs::create_dir_all(&folder).expect("folder");
    let secret = rig.dir.path().join("home").join(".ssh");
    let mut call = maker(&rig.folder("work"));
    call.deny_paths = vec![folder.display().to_string(), secret.display().to_string()];
    let s_abs = secret.canonicalize().expect("secret");
    let sent = settings_for(&call, &[], &rig.machine, Some(Path::new(TEMP)));
    let deny = sent["permissions"]["deny"].as_array().expect("deny").clone();
    assert!(deny.contains(&json!(format!("Read(/{}/**)", s_abs.display()))));
    let once = deny.iter().filter(|r| **r == json!(format!("Read(/{})", s_abs.display()))).count();
    assert_eq!(once, 1, "a path given twice is denied once");
    assert_eq!(
        sent["sandbox"]["filesystem"]["denyRead"],
        json!(shut_with(&[&folder.canonicalize().expect("folder"), &s_abs]))
    );
}

// ───────────────────────── through run(): a stand-in claude that records what it was started with ─────────────────────────

const RESULT_LINE: &str = concat!(
    r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":0,"#,
    r#""structured_output":{"ok":true}}'"#
);

/// A rig whose CLAUDE_CODE_BIN is a shell script in its folder. The script first writes down what it was started with:
/// `argv`, `settings.json` (the --settings file), `env`, `prompt` and its own `pid`, all in STUB_DIR. Then it runs
/// `body`. `path` replaces the machine's PATH when given.
fn stub_rig(body: &str, path: Option<&str>) -> Rig {
    let dir = tempfile::tempdir().expect("a temp folder");
    let script = dir.path().join("claude-stub");
    let text = format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$@\" > \"$STUB_DIR/argv\"\n\
         prev=\"\"\n\
         for a in \"$@\"; do\n\
           if [ \"$prev\" = \"--settings\" ]; then cp \"$a\" \"$STUB_DIR/settings.json\"; fi\n\
           prev=\"$a\"\n\
         done\n\
         env > \"$STUB_DIR/env\"\n\
         cat > \"$STUB_DIR/prompt\"\n\
         echo $$ > \"$STUB_DIR/pid\"\n\
         {body}\n"
    );
    fs::write(&script, text).expect("the stub");
    fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("stub mode");
    let stub_dir = dir.path().display().to_string();
    let stub = script.display().to_string();
    let mut vars = vec![("CLAUDE_CODE_BIN", stub.as_str()), ("STUB_DIR", stub_dir.as_str())];
    if let Some(path) = path {
        vars.push(("PATH", path));
    }
    Rig::build(dir, &vars, |_| {})
}

/// A folder with programs that pass as bubblewrap and socat (they exit 0), for a PATH of its own.
fn sandbox_tools(names: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().expect("tools folder");
    for name in names {
        let path = dir.path().join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("tool");
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("tool mode");
    }
    dir
}

fn path_with_tools(tools: &TempDir) -> String {
    format!("{}:{}", tools.path().display(), std::env::var("PATH").unwrap_or_default())
}

fn stub_out(rig: &Rig, name: &str) -> String {
    fs::read_to_string(rig.dir.path().join(name)).unwrap_or_default()
}

fn stub_settings(rig: &Rig) -> Value {
    serde_json::from_str(&stub_out(rig, "settings.json")).expect("the settings the stub read")
}

fn alive(pid: i64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit(')').next().is_some_and(|rest| !rest.trim_start().starts_with('Z')))
}

fn guard_with(total: u64, per_job: u64) -> Arc<Guard> {
    Guard::new(Limits { total, per_job }, Place::Watch)
}

#[test]
fn test_run_sends_the_sandbox_block_when_bwrap_and_socat_pass_the_check() {
    let tools = sandbox_tools(&["bwrap", "socat"]);
    let path = path_with_tools(&tools);
    let rig = stub_rig(RESULT_LINE, Some(&path));
    let res = run_with(&rig, &maker(&rig.folder("sb")), "auto");
    assert!(res.ok, "{:?}", res.error);
    let sent = stub_settings(&rig);
    assert_eq!(sent["sandbox"]["enabled"], json!(true));
    assert_eq!(sent["permissions"]["blockReadsOutsideWorkingDirectories"], json!(true));
}

#[test]
fn test_run_sends_no_sandbox_block_when_only_socat_is_there() {
    let tools = sandbox_tools(&["socat"]);
    let path = path_with_tools(&tools);
    let rig = stub_rig(RESULT_LINE, Some(&path));
    let res = run_with(&rig, &maker(&rig.folder("nosb")), "auto");
    assert!(res.ok, "{:?}", res.error);
    assert!(stub_settings(&rig).get("sandbox").is_none());
}

#[test]
fn test_run_required_without_the_programs_refuses_and_starts_nothing() {
    let tools = sandbox_tools(&["socat"]);
    let path = path_with_tools(&tools);
    let rig = stub_rig(RESULT_LINE, Some(&path));
    let res = run_with(&rig, &maker(&rig.folder("req")), "required");
    assert_eq!(res.error.as_deref(), Some(SANDBOX_MISSING));
    assert!(!rig.dir.path().join("argv").exists(), "the stand-in never ran");
}

#[test]
fn test_run_required_with_the_programs_starts_with_the_sandbox() {
    let tools = sandbox_tools(&["bwrap", "socat"]);
    let path = path_with_tools(&tools);
    let rig = stub_rig(RESULT_LINE, Some(&path));
    let res = run_with(&rig, &maker(&rig.folder("req-ok")), "required");
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(stub_settings(&rig)["sandbox"]["failIfUnavailable"], json!(true));
}

#[test]
fn test_run_sends_thread_variables_to_programs_but_not_to_the_council() {
    let rig = stub_rig(RESULT_LINE, None);
    assert!(run_with(&rig, &maker(&rig.folder("threads")), "auto").ok);
    assert!(stub_out(&rig, "env").lines().any(|l| l.starts_with("OMP_NUM_THREADS=")));
    assert!(stub_out(&rig, "env").lines().any(|l| l == "MALLOC_ARENA_MAX=2"));
    let council = cc_call(&rig.folder("council"), "council", 60.0, false, None, None);
    assert!(run_with(&rig, &council, "auto").ok);
    assert!(!stub_out(&rig, "env").lines().any(|l| l.starts_with("OMP_NUM_THREADS=")));
}

#[test]
fn test_run_enters_the_job_and_leaves_nothing_the_agent_started_alive() {
    let body = "sleep 30 &\necho $! > \"$STUB_DIR/child\"\n".to_string() + RESULT_LINE;
    let rig = stub_rig(&body, None);
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard_with(1 << 30, 1 << 30),
        rig.machine.clone(),
    );
    let res = backend.run(&maker(&rig.folder("job")), None);
    assert!(res.ok, "{:?}", res.error);
    let child: i64 = stub_out(&rig, "child").trim().parse().expect("the child's pid");
    assert!(!alive(child), "the agent's sleep is gone");
}

#[test]
fn test_run_escaped_child_holding_stdout_does_not_hold_up_the_call() {
    let body = "setsid -f sleep 12\n".to_string() + RESULT_LINE;
    let rig = stub_rig(&body, None);
    let t0 = Instant::now();
    let res = run_with(&rig, &maker(&rig.folder("escape")), "auto");
    let elapsed = t0.elapsed();
    assert!(res.ok, "{:?}", res.error);
    assert!(elapsed < Duration::from_secs(11), "{elapsed:?}");
}

type Lines = Arc<parking_lot::Mutex<Vec<String>>>;

fn says_it_waits(seen: &Lines) -> bool {
    seen.lock().iter().any(|t| t.contains("waits for free memory"))
}

/// Until the wait for memory was said (it is said after three seconds), at most 30 seconds.
fn until_it_says_so(seen: &Lines) {
    let t0 = Instant::now();
    while !says_it_waits(seen) && t0.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn test_run_waits_for_memory_before_the_time_limit_starts() {
    let rig = stub_rig(RESULT_LINE, None);
    let guard = guard_with(600 << 20, 512 << 20);
    let hog = guard.start(Kind::Agent, "hog", None, None).expect("the hog starts");
    let seen: Lines = Arc::default();
    let told = seen.clone();
    let release = std::thread::spawn(move || {
        until_it_says_so(&told);
        drop(hog);
    });
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard,
        rig.machine.clone(),
    );
    let listen = |text: &str| seen.lock().push(text.to_string());
    let res = backend.run(&cc_call(&rig.folder("wait"), "maker", 1.0, true, None, None), Some(&listen));
    release.join().expect("release");
    assert!(res.ok, "the time limit started after the wait: {:?}", res.error);
    assert!(res.duration_s < 1.0, "the wait is not in the duration: {}", res.duration_s);
    assert!(says_it_waits(&seen));
}

#[test]
fn test_run_wait_for_memory_can_be_cancelled() {
    let rig = stub_rig(RESULT_LINE, None);
    let guard = guard_with(600 << 20, 512 << 20);
    let hog = guard.start(Kind::Agent, "hog", None, None).expect("the hog starts");
    let cancel = Arc::new(Signal::new());
    let setter = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.set();
        })
    };
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard,
        rig.machine.clone(),
    );
    let mut call = maker(&rig.folder("cancelwait"));
    call.cancel = Some(cancel);
    let t0 = Instant::now();
    let res = backend.run(&call, None);
    setter.join().expect("setter");
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
    assert!(!rig.dir.path().join("argv").exists(), "nothing was started");
    drop(hog);
}

#[test]
fn test_run_council_seat_is_held_back_only_by_seats() {
    // A seat holds 512 MB. Total 1.2 GB: another seat fits beside it, an agent (1 GB share) does not.
    let rig = stub_rig(RESULT_LINE, None);
    let guard = guard_with(1200 << 20, 2 << 30);
    let seat = guard.start(Kind::Seat, "seat", None, None).expect("the seat starts");
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard,
        rig.machine.clone(),
    );
    let seen: Lines = Arc::default();
    let listen = |text: &str| seen.lock().push(text.to_string());
    let council = cc_call(&rig.folder("seat-council"), "council", 30.0, false, None, None);
    assert!(backend.run(&council, Some(&listen)).ok);
    assert!(!says_it_waits(&seen), "a seat waits for no seat");

    let cancel = Arc::new(Signal::new());
    let setter = {
        let (cancel, told) = (cancel.clone(), seen.clone());
        std::thread::spawn(move || {
            until_it_says_so(&told);
            cancel.set();
        })
    };
    let mut maker_call = maker(&rig.folder("seat-maker"));
    maker_call.cancel = Some(cancel);
    let res = backend.run(&maker_call, Some(&listen));
    setter.join().expect("setter");
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
    assert!(says_it_waits(&seen), "an agent waits");
    drop(seat);
}

#[test]
fn test_run_reports_a_stopped_program_and_the_kills_for_memory() {
    // The agent's own program uses more than the job's 200 MB: it is stopped and the call says so.
    let body = "exec python3 -c 'import time; x = bytearray(300 * 1024 * 1024); time.sleep(20)'";
    let rig = stub_rig(body, None);
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard_with(1 << 30, 200 << 20),
        rig.machine.clone(),
    );
    let res = backend.run(&cc_call(&rig.folder("mem"), "maker", 60.0, true, None, None), None);
    assert!(res.memory_kills >= 1, "{res:?}");
    assert!(!res.unavailable);
    assert!(res.error.as_deref().is_some_and(|e| e.starts_with("Claude Code was stopped")), "{:?}", res.error);
}

#[test]
fn test_a_listener_that_panics_while_waiting_leaves_the_queue_alone() {
    let rig = stub_rig(RESULT_LINE, None);
    let guard = guard_with(600 << 20, 512 << 20);
    let hog = guard.start(Kind::Agent, "hog", None, None).expect("the hog starts");
    let cancel = Arc::new(Signal::new());
    let setter = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.set();
        })
    };
    let boom = |_: &str| panic!("listener exploded");
    let mut call = maker(&rig.folder("boom-wait"));
    call.cancel = Some(cancel);
    let backend = ClaudeCodeBackend::new(
        &AgentConfig::new("claude-code", None, "anthropic"),
        &settings("auto", &[]),
        guard.clone(),
        rig.machine.clone(),
    );
    let res = backend.run(&call, Some(&boom));
    setter.join().expect("setter");
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
    assert_eq!(guard.waiting(), 0, "the job left the queue");
    drop(hog);
}

#[test]
fn test_a_nan_in_a_good_result_is_still_the_result() {
    let rig = stub_rig(RESULT_LINE, None);
    let mut log = fs::File::create(rig.dir.path().join("log")).expect("log");
    let mut seen = Seen::default();
    seen.take_line(
        r#"{"type": "result", "subtype": "success", "is_error": false, "result": "done", "total_cost_usd": NaN,
            "structured_output": {"a": Infinity}}"#,
        &mut log,
        None,
    );
    let event = seen.result.expect("the result event is kept");
    assert_eq!(event["subtype"], "success");
}

#[test]
fn test_deny_rules_follow_links_and_dots_as_python_does() {
    let dir = tempfile::tempdir().expect("a folder");
    let link = dir.path().join("dangling");
    std::os::unix::fs::symlink(dir.path().join("missing-target"), &link).expect("link");
    let through = dir.path().join("missing").join("..").join("kept");
    let rules = deny_rules(&[link.display().to_string(), through.display().to_string()]);
    let dangling = realpath(&link);
    let kept = realpath(&through);
    assert_eq!(kept, dir.path().canonicalize().expect("dir").join("kept"));
    assert!(rules.contains(&format!("Read(/{})", dangling.display())));
    assert!(rules.contains(&format!("Read(/{})", kept.display())));
}

#[test]
fn test_every_call_has_a_folder_of_its_own_for_temporary_files() {
    // All agents once shared Claude Code's folder in /tmp: one could read or overwrite what another had put there.
    let tools = sandbox_tools(&["bwrap", "socat"]);
    let path = path_with_tools(&tools);
    let body = format!("echo old > \"$CLAUDE_CODE_TMPDIR/note\"; ls -ld \"$CLAUDE_CODE_TMPDIR\" > \"$STUB_DIR/mode\"\n{RESULT_LINE}");
    let rig = stub_rig(&body, Some(&path));
    let mut seen = Vec::new();
    for name in ["one", "two"] {
        let res = run_with(&rig, &maker(&rig.folder(name)), "auto");
        assert!(res.ok, "{:?}", res.error);
        let env = stub_out(&rig, "env");
        let own = env.lines().find_map(|l| l.strip_prefix("CLAUDE_CODE_TMPDIR=")).expect("a temp folder in the environment");
        assert!(stub_out(&rig, "mode").starts_with("drwx------"), "only its owner may look into it");
        assert!(!Path::new(own).exists(), "it goes with the call");
        let own_abs = realpath(Path::new(own));
        let shared = own_abs.parent().expect("the folder of all calls").display().to_string();
        let files = stub_settings(&rig)["sandbox"]["filesystem"].clone();
        let has = |key: &str, path: &str| files[key].as_array().expect("paths").contains(&json!(path));
        assert!(has("denyRead", &shared) && has("denyRead", &claude_temp().display().to_string()), "{files}");
        assert!(has("allowRead", &own_abs.display().to_string()), "{files}");
        seen.push(own.to_string());
    }
    let seat = cc_call(&rig.folder("seat"), "council", 60.0, false, None, None);
    let sent = settings_for(&seat, &[], &rig.machine, Some(Path::new(TEMP)));
    assert_eq!(sent["sandbox"]["filesystem"]["allowRead"], json!([]), "a council seat reads nothing");
    assert_ne!(seen[0], seen[1]);
}

#[test]
fn test_temporary_files_of_a_killed_factory_are_removed() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let root = dir.path().join("agents");
    let mine = own_temp(&root).expect("a folder");
    let mut ended = Command::new("true").spawn().expect("a program");
    let dead = root.join(format!("{}-left", ended.id()));
    ended.wait().expect("it ends");
    let other = root.join("notes");
    for folder in [&dead, &other] {
        fs::create_dir_all(folder.join("deep")).expect("folder");
    }
    let next = own_temp(&root).expect("a second folder");
    assert!(!dead.exists(), "its factory no longer runs");
    assert!(mine.path().exists() && next.path().exists() && other.exists(), "what lives or has another name stays");
}
