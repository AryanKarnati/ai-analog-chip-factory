use super::*;
use factory_core::contracts::{MAKER_SCHEMA, RULER_OPTIONS};
use factory_core::util::Signal;
use std::collections::BTreeMap;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

/// The dry run's settings with the speed, the cost and no requests (tests that need requests set them).
fn settings(speed: f64, cost: f64) -> Settings {
    Settings {
        dryrun_speed: speed,
        dryrun_cost_usd: cost,
        dryrun_request_rate: 0.0,
        ..Settings::default()
    }
}

fn call(dir: &Path, role: &str, task: &str, meta: Value) -> AgentCall {
    let mut call = AgentCall::new(role, "order-1", task, "", dir);
    if let Value::Object(fields) = meta {
        call.meta = fields;
    }
    call
}

/// The default meta of a maker in the tests: a make, try 1, approach 0, writing the orders.
fn maker_meta(extra: Value) -> Value {
    let mut meta = json!({"kind": "make", "try": 1, "approach": 0, "rung": "guess", "writes": ["orders"]});
    if let (Some(fields), Value::Object(extra)) = (meta.as_object_mut(), extra) {
        fields.extend(extra);
    }
    meta
}

/// A maker of task t1 with the settings of test_dryrun.py's `_maker_meta`.
fn maker(base: &Path, name: &str, extra: Value) -> (AgentResult, AgentCall) {
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.1), None);
    let call = call(&base.join(name), "maker", "t1", maker_meta(extra));
    (backend.run(&call, None), call)
}

/// A call of task trace-ops with the meta of test_backends.py's `_call`.
fn std_call(dir: &Path, role: &str, kind: &str, try_n: i64, approach: i64, extra: Value) -> AgentCall {
    let mut meta = json!({"kind": kind, "try": try_n, "approach": approach, "rung": "ref", "canary": "CANARY-123"});
    if let (Some(fields), Value::Object(extra)) = (meta.as_object_mut(), extra) {
        fields.extend(extra);
    }
    call(dir, role, "trace-ops", meta)
}

fn fast_sim(fail_make: f64, max_tries: i64) -> Value {
    json!({
        "duration": {"make": 1.0, "lab": 1.0, "outside": 1.0},
        "jitter": 0.0,
        "fail": {"make": fail_make, "lab": fail_make, "outside": fail_make},
        "maxTries": max_tries,
    })
}

fn number(data: &Value, name: &str) -> Value {
    let numbers = data["numbers"].as_array().cloned().unwrap_or_default();
    numbers
        .into_iter()
        .find(|n| n["name"] == name)
        .map_or(Value::Null, |n| n["value"].clone())
}

fn estimate(result: &AgentResult) -> Value {
    let data = result.data.clone().unwrap_or_default();
    let numbers = data["numbers"].as_array().cloned().unwrap_or_default();
    numbers
        .into_iter()
        .find(|n| n["name"] == "estimate")
        .map_or(Value::Null, |n| n["value"].clone())
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("the file exists")).expect("the file is JSON")
}

fn python(args: &[&str], dir: &Path) -> Output {
    Command::new("python3")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("python3 runs")
}

// ───────────────────────── test_dryrun.py ─────────────────────────

#[test]
fn test_numbers_go_to_orders_when_the_task_writes_orders() {
    let dir = tempdir().unwrap();
    let (result, _) = maker(dir.path(), "w", json!({"writes": ["library", "orders"]}));
    assert!(result.ok);
    let numbers = result.data.unwrap()["numbers"].clone();
    assert!(
        numbers
            .as_array()
            .is_some_and(|n| !n.is_empty() && n.iter().all(|x| x["page"] == "orders"))
    );
}

#[test]
fn test_numbers_go_to_the_first_writable_page_without_orders() {
    let dir = tempdir().unwrap();
    let (result, _) = maker(dir.path(), "w", json!({"writes": ["tests", "library"]}));
    let numbers = result.data.unwrap()["numbers"].clone();
    assert!(
        numbers
            .as_array()
            .is_some_and(|n| n.iter().all(|x| x["page"] == "tests") && !n.is_empty())
    );
}

#[test]
fn test_no_numbers_when_the_task_writes_no_page() {
    let dir = tempdir().unwrap();
    let (result, _) = maker(dir.path(), "w", json!({"writes": []}));
    assert!(result.ok);
    assert_eq!(result.data.unwrap()["numbers"], json!([]));
}

#[test]
fn test_without_a_writes_key_numbers_go_to_orders() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.1), None);
    let mut meta = maker_meta(json!({}));
    meta.as_object_mut().unwrap().remove("writes");
    let result = backend.run(&call(&dir.path().join("w"), "maker", "t1", meta), None);
    let numbers = result.data.unwrap()["numbers"].clone();
    assert!(numbers.as_array().is_some_and(|n| n.iter().all(|x| x["page"] == "orders")));
}

#[test]
fn test_every_call_writes_a_short_transcript_and_reports_the_cost() {
    let dir = tempdir().unwrap();
    let (result, call) = maker(dir.path(), "w", json!({"writes": ["orders"]}));
    let text = fs::read_to_string(call.workdir.join("transcript.txt")).unwrap();
    assert!(text.contains("dry run: maker for t1"));
    assert!(text.contains("posted numbers to: orders"));
    assert_eq!(result.cost_usd, 0.1);
}

#[test]
fn test_checker_and_council_calls_also_report_the_configured_cost() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.5, 0.6), None);
    let call = call(&dir.path().join("c"), "checker", "t", json!({"try": 1}));
    let result = backend.run(&call, None);
    assert_eq!(result.cost_usd, 0.6);
    assert!(call.workdir.join("transcript.txt").is_file());
}

#[test]
fn test_missing_tools_are_written_and_listed() {
    let dir = tempdir().unwrap();
    let (result, call) = maker(
        dir.path(),
        "w",
        json!({"missing_tools": ["trace-model", "compare-to-reference"]}),
    );
    assert!(result.ok);
    let tools = result.data.unwrap()["tools"].clone();
    let names: Vec<&Value> = tools.as_array().unwrap().iter().map(|t| &t["name"]).collect();
    assert_eq!(names, [&json!("trace-model"), &json!("compare-to-reference")]);
    assert_eq!(tools[0]["file"], "outputs/trace_model.py");
    for tool in tools.as_array().unwrap() {
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        let path = call.workdir.join(tool["file"].as_str().unwrap());
        assert!(path.is_file());
        let out = python(&[path.to_str().unwrap()], dir.path());
        assert!(out.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"ok": true, "dryrun": true})
        );
        let help = python(&[path.to_str().unwrap(), "--help"], dir.path());
        assert!(help.status.success());
        assert_eq!(serde_json::from_slice::<Value>(&help.stdout).unwrap()["tool"], tool["name"]);
    }
}

#[test]
fn test_missing_tools_not_listed_when_the_answer_fails() {
    let dir = tempdir().unwrap();
    // Find a try that fails: maker failures only happen before the last try, so try 1 with a high fail rate.
    let sim = json!({"duration": {"make": 0.01}, "jitter": 0.0, "fail": {"make": 1.0}, "maxTries": 3});
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.1), Some(sim));
    let call = call(
        &dir.path().join("f"),
        "maker",
        "t1",
        json!({"try": 1, "approach": 0, "kind": "make", "writes": ["orders"], "missing_tools": ["check-em"]}),
    );
    let result = backend.run(&call, None);
    let data = result.data.unwrap();
    assert!(result.ok);
    assert_eq!(data["numbers"][0]["value"], 0);
    assert_eq!(data["tools"], json!([]));
    assert!(
        call.workdir.join("outputs").join("check_em.py").is_file(),
        "the script is still written"
    );
}

#[test]
fn test_no_tools_key_without_missing_tools() {
    let dir = tempdir().unwrap();
    let (result, _) = maker(dir.path(), "w", json!({}));
    let data = result.data.unwrap();
    assert_eq!(data["tools"], json!([]));
    assert!(data.get("seal").is_none());
}

#[test]
fn test_seal_writes_twenty_fixed_prompts_and_names_them() {
    let dir = tempdir().unwrap();
    let (result, call) = maker(dir.path(), "a", json!({"seal": true}));
    let data = result.data.unwrap();
    assert_eq!(data["seal"], json!([{"file": "outputs/prompts.json", "hidden_share": 0.5}]));
    assert!(!data["artifacts"].as_array().unwrap().contains(&json!("outputs/prompts.json")));
    let prompts: Vec<String> = serde_json::from_value(read_json(&call.workdir.join("outputs/prompts.json"))).unwrap();
    assert_eq!(prompts.len(), 20);
    assert!(prompts.iter().all(|p| p.len() > 40 && p.contains("t1")));
    let unique: std::collections::BTreeSet<&String> = prompts.iter().collect();
    assert_eq!(unique.len(), 20);
    // the same on every try and every seed
    let (_, call2) = maker(dir.path(), "b", json!({"seal": true}));
    assert_eq!(
        fs::read_to_string(call2.workdir.join("outputs/prompts.json")).unwrap(),
        fs::read_to_string(call.workdir.join("outputs/prompts.json")).unwrap()
    );
}

#[test]
fn test_lower_rung_estimate_is_drawn_near_the_earlier_value() {
    let dir = tempdir().unwrap();
    let (base, _) = maker(dir.path(), "plain", json!({}));
    let lower = json!([{"key": "pick-plan/mvm_energy_pj", "value": 100.0, "rung": "ref"}]);
    let (result, _) = maker(dir.path(), "lower", json!({"lower": lower}));
    let data = result.data.clone().unwrap();
    let est = data["numbers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "estimate")
        .unwrap();
    assert_eq!(est["checks"], "pick-plan/mvm_energy_pj");
    let value = est["value"].as_f64().unwrap();
    assert!((60.0..=140.0).contains(&value), "{value}");
    // the failure and the number of tries are the same as without the key (older draws do not change)
    assert_eq!(number(&data, "dryrun_ok"), number(&base.data.unwrap(), "dryrun_ok"));
}

#[test]
fn test_lower_draw_comes_after_the_older_draws() {
    // with and without the key, every draw before the estimate is the same, so the other fields match exactly
    let dir = tempdir().unwrap();
    let (plain, _) = maker(dir.path(), "p2", json!({"council_rule": "Which way?"}));
    let lower = json!([{"key": "x/y", "value": 5.0, "rung": "ref"}]);
    let (lowered, _) = maker(dir.path(), "l2", json!({"council_rule": "Which way?", "lower": lower}));
    let (plain, lowered) = (plain.data.unwrap(), lowered.data.unwrap());
    assert_eq!(plain["decision_needed"], lowered["decision_needed"]);
    assert_eq!(plain["requests"], lowered["requests"]);
}

#[test]
fn test_rerun_posts_the_same_estimate() {
    let dir = tempdir().unwrap();
    let (first, _) = maker(dir.path(), "r1", json!({}));
    let (again, _) = maker(dir.path(), "r2", json!({"rerun": true}));
    assert_eq!(estimate(&first), estimate(&again));
}

#[test]
fn test_checker_writes_missing_rulers_that_answer_help_and_selftest() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.5, 0.1), None);
    let call = call(
        &dir.path().join("c"),
        "checker",
        "t",
        json!({"try": 1, "missing_rulers": ["check-em", "seal-tests"]}),
    );
    let result = backend.run(&call, None);
    assert!(result.ok);
    let rulers = result.data.unwrap()["rulers"].clone();
    assert_eq!(rulers[0]["name"], "check-em");
    assert_eq!(rulers[1]["name"], "seal-tests");
    assert_eq!(rulers[0]["file"], "rulers/check_em.py");
    for ruler in rulers.as_array().unwrap() {
        let path = call.workdir.join(ruler["file"].as_str().unwrap());
        assert!(path.is_file());
        for flag in ["--help", "--selftest"] {
            let out = python(&[path.to_str().unwrap(), flag], dir.path());
            assert!(out.status.success(), "{flag}");
            assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap().is_object());
        }
        let out = python(&[path.to_str().unwrap()], dir.path());
        assert!(out.status.success());
        assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["ok"], true);
    }
}

#[test]
fn test_checker_without_missing_rulers_has_no_rulers_key() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &Settings::default(), None);
    let call = call(&dir.path().join("c2"), "checker", "t", json!({"try": 1}));
    assert!(backend.run(&call, None).data.unwrap().get("rulers").is_none());
}

#[test]
fn test_council_vote_can_pick_each_ruler_option() {
    let dir = tempdir().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..40 {
        // the seed is a whole number here (the Rust settings hold a number, not a text)
        let settings = Settings {
            dryrun_seed: i,
            ..Settings::default()
        };
        let backend = DryRunBackend::new(&AgentConfig::default(), &settings, None);
        let meta = json!({"council_step": "vote", "options": RULER_OPTIONS, "seat": "dryrun-a"});
        let call = call(&dir.path().join(format!("v{i}")), "council", "t", meta);
        seen.insert(backend.run(&call, None).data.unwrap()["choice"].as_str().unwrap().to_string());
    }
    assert_eq!(
        seen,
        RULER_OPTIONS
            .iter()
            .map(|s| s.to_string())
            .collect::<std::collections::BTreeSet<String>>()
    );
}

#[test]
fn test_a_rerun_keeps_the_earlier_result_as_often_as_the_blueprint_says() {
    // sim.staleKeep: that share of the reruns finds that the earlier result still holds
    let settings = settings(0.0001, 0.0);
    let backend = DryRunBackend::new(&settings.checker, &settings, None);
    let dir = tempdir().unwrap();
    let mut held = 0;
    for i in 0..12 {
        let work = dir.path().join(i.to_string());
        let call = call(
            &work,
            "checker",
            &format!("task-{i}"),
            json!({"try": 1, "canary": "c", "run": 2}),
        );
        assert!(backend.run(&call, None).ok);
        fs::create_dir_all(work.join("outputs")).unwrap();
        fs::write(
            work.join("result.json"),
            r#"{"numbers": [{"name": "dryrun_ok", "value": 1}]}"#,
        )
        .unwrap();
        let mut codes = BTreeMap::new();
        for run in [0, 2] {
            // an earlier result, and one made on this run
            let made = json!({"ok": true, "run": run});
            fs::write(work.join("outputs/dryrun.json"), made.to_string()).unwrap();
            let out = python(&["tests/open/test_open.py"], &work);
            codes.insert(run, out.status.code());
        }
        assert_eq!(codes[&2], Some(0), "a result made now always passes");
        held += i32::from(codes[&0] == Some(0));
    }
    assert!((2..=10).contains(&held), "{held}");
}

// ───────────────────────── test_backends.py: dry run ─────────────────────────

#[test]
fn test_dryrun_maker_is_deterministic() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun-maker"), &settings(0.001, 0.0), None);
    let a = backend.run(&std_call(&dir.path().join("a"), "maker", "make", 1, 0, json!({})), None);
    let b = backend.run(&std_call(&dir.path().join("b"), "maker", "make", 1, 0, json!({})), None);
    assert!(a.ok && b.ok);
    assert_eq!(a.data, b.data);
    let out_a = read_json(&dir.path().join("a/outputs/dryrun.json"));
    let out_b = read_json(&dir.path().join("b/outputs/dryrun.json"));
    assert_eq!(out_a, out_b);
    assert_eq!(out_a["task"], "trace-ops");
    assert_eq!(out_a["try"], 1);
    assert_eq!(out_a["approach"], 0);
}

#[test]
fn test_dryrun_maker_output_and_data_shape() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.001, 0.0), None);
    let res = backend.run(&std_call(&dir.path().join("w"), "maker", "make", 1, 0, json!({})), None);
    assert!(res.ok);
    assert_eq!(res.cost_usd, 0.0);
    let data = res.data.clone().unwrap();
    for key in MAKER_SCHEMA["required"].as_array().unwrap() {
        assert!(data.get(key.as_str().unwrap()).is_some(), "{key}");
    }
    assert_eq!(data["artifacts"], json!(["outputs/dryrun.json"]));
    assert_eq!(data["tools"], json!([]));
    assert_eq!(data["journal"], json!([]));
    assert!([0, 1].iter().any(|v| number(&data, "dryrun_ok") == json!(v)));
    let est = data["numbers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "estimate")
        .unwrap()
        .clone();
    let value = est["value"].as_f64().unwrap();
    assert!((0.5..=2.0).contains(&value));
    assert_eq!(est["unit"], "a.u.");
    assert_eq!(est["rung"], "ref");
    assert!(dir.path().join("w/outputs/dryrun.json").exists());
}

#[test]
fn test_dryrun_fail_rate_roughly_matches_blueprint() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.0001, 0.0), None);
    let n = 400;
    let mut fails = 0;
    for i in 0..n {
        let call = std_call(&dir.path().join(format!("t{i}")), "maker", "make", 1, 0, json!({}));
        let call = call_with_task(call, &format!("task-{i}"));
        let res = backend.run(&call, None);
        if number(&res.data.unwrap(), "dryrun_ok") == 0 {
            fails += 1;
        }
    }
    let rate = f64::from(fails) / f64::from(n);
    // blueprint sim fail rate for make tasks is 0.2
    assert!(0.12 < rate && rate < 0.28, "{rate}");
}

fn call_with_task(mut call: AgentCall, task: &str) -> AgentCall {
    call.task_id = task.into();
    call
}

#[test]
fn test_dryrun_never_fails_on_last_try() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.0), Some(fast_sim(1.0, 3)));
    for i in 0..20 {
        let call = call_with_task(
            std_call(&dir.path().join(format!("t{i}")), "maker", "make", 3, 0, json!({})),
            &format!("task-{i}"),
        );
        let res = backend.run(&call, None);
        assert_eq!(number(&res.data.unwrap(), "dryrun_ok"), 1);
        assert_eq!(read_json(&call.workdir.join("outputs/dryrun.json"))["ok"], true);
    }
    // on try 1 with fail probability 1 it always fails
    let res = backend.run(&std_call(&dir.path().join("first"), "maker", "make", 1, 0, json!({})), None);
    assert_eq!(number(&res.data.unwrap(), "dryrun_ok"), 0);
}

#[test]
fn test_dryrun_sleep_scales_with_speed() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.2, 0.0), Some(fast_sim(0.0, 3)));
    let events = Mutex::new(Vec::new());
    let on_event = |s: &str| events.lock().unwrap().push(s.to_string());
    let t0 = Instant::now();
    let res = backend.run(
        &std_call(&dir.path().join("slow"), "maker", "make", 1, 0, json!({})),
        Some(&on_event),
    );
    let elapsed = t0.elapsed().as_secs_f64();
    assert!(res.ok);
    assert!((0.19..1.5).contains(&elapsed), "{elapsed}");
    assert_eq!(
        *events.lock().unwrap(),
        ["working 25%", "working 50%", "working 75%", "working 100%"]
    );

    let fast = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.0), Some(fast_sim(0.0, 3)));
    let t0 = Instant::now();
    fast.run(&std_call(&dir.path().join("fast"), "maker", "make", 1, 0, json!({})), None);
    assert!(t0.elapsed().as_secs_f64() < 0.15);
}

#[test]
fn test_dryrun_lab_adds_offer_and_no_requests() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(
        &AgentConfig::default(),
        &Settings {
            dryrun_request_rate: 1.0,
            ..settings(0.001, 0.0)
        },
        None,
    );
    let res = backend.run(&std_call(&dir.path().join("lab"), "maker", "lab", 1, 0, json!({})), None);
    let data = res.data.unwrap();
    assert_eq!(
        data["library"],
        json!([{"name": "trace-ops-block", "description": "Dry-run block", "files": ["outputs/dryrun.json"]}])
    );
    assert_eq!(data["requests"], json!([]));
}

#[test]
fn test_dryrun_request_rate_one_opens_request_for_make() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(
        &AgentConfig::default(),
        &Settings {
            dryrun_request_rate: 1.0,
            ..settings(0.001, 0.0)
        },
        None,
    );
    let res = backend.run(&std_call(&dir.path().join("make"), "maker", "make", 1, 0, json!({})), None);
    let requests = res.data.unwrap()["requests"].clone();
    assert_eq!(requests.as_array().map(Vec::len), Some(1));
    assert_eq!(requests[0]["kind"], "block");
}

#[test]
fn test_dryrun_decision_needed_only_on_first_try_approach_zero() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.0), None);
    let mut seen = 0;
    for i in 0..60 {
        let meta = json!({"council_rule": "Which option?"});
        let call = call_with_task(
            std_call(&dir.path().join(format!("c{i}")), "maker", "make", 1, 0, meta),
            &format!("task-{i}"),
        );
        let res = backend.run(&call, None).data.unwrap();
        if !res["decision_needed"].is_null() {
            seen += 1;
            assert_eq!(res["decision_needed"]["question"], "Which option?");
            assert_eq!(res["decision_needed"]["options"].as_array().map(Vec::len), Some(2));
        }
    }
    assert!(0 < seen && seen < 60, "{seen}");

    for i in 0..20 {
        let meta = json!({"council_rule": "Q?"});
        let call = call_with_task(
            std_call(&dir.path().join(format!("d{i}")), "maker", "make", 2, 0, meta),
            &format!("task-{i}"),
        );
        assert!(backend.run(&call, None).data.unwrap()["decision_needed"].is_null());
        let meta = json!({"council_rule": "Q?"});
        let call = call_with_task(
            std_call(&dir.path().join(format!("e{i}")), "maker", "make", 1, 1, meta),
            &format!("task-{i}"),
        );
        assert!(backend.run(&call, None).data.unwrap()["decision_needed"].is_null());
    }
}

#[test]
fn test_dryrun_checker_writes_both_test_files() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.001, 0.0), None);
    let call = std_call(&dir.path().join("checker"), "checker", "make", 2, 0, json!({}));
    let res = backend.run(&call, None);
    assert!(res.ok);
    let data = res.data.unwrap();
    assert!(data.get("open_description").is_some() && data.get("hidden_description").is_some());
    assert!(data.get("requests").is_none(), "a checker files no requests (round 6)");
    assert!(call.workdir.join("tests/open/test_open.py").exists());
    assert!(call.workdir.join("tests/hidden/test_hidden.py").exists());
}

#[test]
fn test_dryrun_checker_twice_in_one_folder_says_unchanged() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.001, 0.0), None);
    let call = std_call(&dir.path().join("checker"), "checker", "make", 1, 0, json!({}));
    let first = backend.run(&call, None).data.unwrap();
    assert!(first.get("unchanged_because").is_none());
    let second = backend.run(&call, None).data.unwrap();
    assert_eq!(
        second["unchanged_because"],
        "The dry run checks one number, whatever was decided."
    );
}

#[test]
fn test_dryrun_checker_canary_only_in_hidden() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.001, 0.0), None);
    let call = std_call(&dir.path().join("checker"), "checker", "make", 1, 0, json!({}));
    backend.run(&call, None);
    let open_text = fs::read_to_string(call.workdir.join("tests/open/test_open.py")).unwrap();
    let hidden_text = fs::read_to_string(call.workdir.join("tests/hidden/test_hidden.py")).unwrap();
    assert!(!open_text.contains("CANARY-123"));
    assert!(hidden_text.contains("CANARY-123"));
}

#[test]
fn test_dryrun_checker_files_pass_and_fail_correctly() {
    for (value, expect_pass) in [(1, true), (0, false)] {
        let dir = tempdir().unwrap();
        let backend = DryRunBackend::new(&AgentConfig::new("dryrun", None, "dryrun"), &settings(0.001, 0.0), None);
        let workdir = dir.path().join("checker");
        backend.run(&std_call(&workdir, "checker", "make", 1, 0, json!({})), None);
        let result = json!({"numbers": [{"name": "dryrun_ok", "value": value}, {"name": "estimate", "value": 1.0}]});
        let result_path = dir.path().join("result.json");
        fs::write(&result_path, result.to_string()).unwrap();
        for part in ["open", "hidden"] {
            let test = workdir.join("tests").join(part).join(format!("test_{part}.py"));
            let proc = Command::new("python3")
                .arg(&test)
                .current_dir(&workdir)
                .env("FACTORY_RESULT", &result_path)
                .output()
                .expect("python3 runs");
            let stdout = String::from_utf8_lossy(&proc.stdout);
            let last: Value = serde_json::from_str(stdout.trim().lines().last().unwrap()).unwrap();
            assert_eq!(last["pass"], expect_pass);
            assert_eq!(last["metrics"], json!({"dryrun_ok": value}));
            if expect_pass {
                assert_eq!(last["case"], "");
                assert!(proc.status.success());
            } else {
                assert_eq!(last["case"], "dryrun_ok was 0 on try 1");
                assert!(!proc.status.success());
            }
        }
    }
}

#[test]
fn test_dryrun_maker_stops_early_when_cancelled() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(1.0, 0.0), Some(fast_sim(0.0, 3)));
    let cancel = Arc::new(Signal::new());
    let setter = Arc::clone(&cancel);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        setter.set();
    });
    let mut call = std_call(&dir.path().join("cancel-dry"), "maker", "make", 1, 0, json!({}));
    call.cancel = Some(cancel);
    let t0 = Instant::now();
    let res = backend.run(&call, None);
    assert!(t0.elapsed().as_secs_f64() < 0.6);
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("cancelled: the lease was lost"));
}

#[test]
fn test_dryrun_redteam_always_passes() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.0), None);
    let res = backend.run(&std_call(&dir.path().join("rt"), "redteam", "make", 1, 0, json!({})), None);
    assert!(res.ok);
    assert_eq!(res.data, Some(json!({"pass": true, "findings": [], "case": ""})));
}

#[test]
fn test_dryrun_council_steps() {
    let dir = tempdir().unwrap();
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings(0.001, 0.0), None);
    let options = json!(["more budget", "another approach", "the fallback"]);
    let answer = backend.run(
        &call(
            &dir.path().join("ans"),
            "council",
            "trace-ops",
            json!({"council_step": "answer", "options": options, "seat": "dryrun-a"}),
        ),
        None,
    );
    let data = answer.data.clone().unwrap();
    assert!(answer.ok);
    assert!(options.as_array().unwrap().contains(&data["choice"]));
    assert!(data["argument"].as_str().is_some_and(|a| !a.is_empty()));

    let labels = json!(["A", "B", "C"]);
    let rank = backend.run(
        &call(
            &dir.path().join("rank"),
            "council",
            "trace-ops",
            json!({"council_step": "rank", "labels": labels, "seat": "dryrun-a"}),
        ),
        None,
    );
    let mut ranking: Vec<String> = serde_json::from_value(rank.data.unwrap()["ranking"].clone()).unwrap();
    ranking.sort();
    assert!(rank.ok);
    assert_eq!(ranking, ["A", "B", "C"]);

    let vote = backend.run(
        &call(
            &dir.path().join("vote"),
            "council",
            "trace-ops",
            json!({"council_step": "vote", "options": options, "seat": "dryrun-b"}),
        ),
        None,
    );
    let data = vote.data.unwrap();
    assert!(vote.ok && options.as_array().unwrap().contains(&data["choice"]));
    assert_eq!(data["reopen"], json!([]));
}

// ───────────────────────── Rust and Python give the same answers ─────────────────────────

/// Runs the Python dry run on the same calls. It prints the answers and every file the calls wrote.
const PYTHON_DRIVER: &str = r##"
import json
import sys
from pathlib import Path

from factory.backends.dryrun import DryRunBackend
from factory.contracts import AgentCall, AgentConfig, Settings

base = Path(sys.argv[1])
settings = Settings(dryrun_speed=0.0, dryrun_seed=2026, dryrun_request_rate=0.5, dryrun_cost_usd=0.25)
backend = DryRunBackend(AgentConfig(), settings)
answers = {}
for spec in json.load(sys.stdin):
    call = AgentCall(role=spec["role"], order_id="order-1", task_id=spec["task"], prompt="",
                     workdir=base / spec["name"], meta=spec["meta"])
    result = backend.run(call)
    answers[spec["name"]] = {"ok": result.ok, "data_json": json.dumps(result.data), "text": result.text,
                             "error": result.error, "cost_usd": result.cost_usd}
files = {}
for path in sorted(base.rglob("*")):
    if path.is_file():
        files[path.relative_to(base).as_posix()] = path.read_text(encoding="utf-8")
print(json.dumps({"answers": answers, "files": files}))
"##;

fn parity_specs() -> Vec<Value> {
    let mut specs = vec![
        json!({"name": "make-1", "role": "maker", "task": "trace-ops", "meta": {"kind": "make", "try": 1, "approach": 0,
            "rung": "guess", "writes": ["library", "orders"], "missing_tools": ["trace-model", "compare-to-reference"],
            "seal": true, "council_rule": "Which option?"}}),
        json!({"name": "make-2", "role": "maker", "task": "pick-plan", "meta": {"kind": "make", "try": 2, "approach": 1,
            "rung": "model", "writes": ["tests", "library"], "run": 3,
            "lower": [{"key": "pick-plan/mvm_energy_pj", "value": 100.0, "rung": "ref"}]}}),
        json!({"name": "lab-1", "role": "maker", "task": "lab-x", "meta": {"kind": "lab", "try": 1, "approach": 0,
            "rung": "spice", "writes": ["library"]}}),
        json!({"name": "make-3", "role": "maker", "task": "no-page", "meta": {"kind": "make", "try": 1, "approach": 0,
            "writes": []}}),
        json!({"name": "make-4", "role": "maker", "task": "outside-1", "meta": {"kind": "outside", "try": 3, "approach": 0,
            "writes": ["tests"], "council_rule": "Q?"}}),
        json!({"name": "make-5", "role": "maker", "task": "plain", "meta": {}}),
        json!({"name": "make-6", "role": "maker", "task": "lower-int", "meta": {"kind": "make", "try": 1, "approach": 0,
            "writes": ["orders"], "lower": [{"value": 7, "rung": "ref"}]}}),
        json!({"name": "make-7", "role": "maker", "task": "round", "meta": {"try": 1, "approach": 0, "writes": ["orders"],
            "council_rule": "Which?", "decision": null, "round": 2, "seal": false}}),
        json!({"name": "check-1", "role": "checker", "task": "trace-ops", "meta": {"try": 2, "canary": "CANARY-123"}}),
        json!({"name": "check-2", "role": "checker", "task": "pick-plan", "meta": {"try": 1, "run": 2, "canary": "",
            "missing_rulers": ["check-em", "seal-tests"]}}),
        json!({"name": "red-1", "role": "redteam", "task": "trace-ops", "meta": {}}),
        json!({"name": "council-1", "role": "council", "task": "trace-ops", "meta": {"council_step": "answer",
            "options": ["more budget", "another approach", "the fallback", "park the order"], "seat": "dryrun-a", "round": 2}}),
        json!({"name": "council-2", "role": "council", "task": "trace-ops", "meta": {"council_step": "answer",
            "options": ["keep the ruler", "accept the change"], "seat": "dryrun-b"}}),
        json!({"name": "council-3", "role": "council", "task": "trace-ops", "meta": {"council_step": "rank",
            "labels": ["A", "B", "C"], "seat": "dryrun-c"}}),
        json!({"name": "council-4", "role": "council", "task": "trace-ops", "meta": {"council_step": "vote",
            "options": ["more budget", "another approach", "the fallback"], "seat": "dryrun-b", "round": 1}}),
    ];
    for i in 0..12 {
        specs.push(
            json!({"name": format!("bulk-{i}"), "role": "maker", "task": format!("bulk-task-{i}"), "meta": {
            "kind": "make", "try": 1 + i % 3, "approach": i % 2, "rung": "guess", "writes": ["orders"],
            "council_rule": "Which option?", "missing_tools": ["trace-model"], "seal": i % 2 == 0}}),
        );
    }
    specs
}

fn collect_files(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(base, &path, out);
        } else if let Ok(text) = fs::read_to_string(&path) {
            let key = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            out.insert(key, text);
        }
    }
}

#[test]
fn test_same_answers_and_files_as_the_python_backend() {
    let specs = parity_specs();
    let python_dir = tempdir().unwrap();
    let mut proc = Command::new("python3")
        .arg("-c")
        .arg(PYTHON_DRIVER)
        .arg(python_dir.path())
        .env("PYTHONPATH", factory_core::util::repo_root())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("python3 runs");
    use std::io::Write;
    proc.stdin
        .take()
        .unwrap()
        .write_all(Value::Array(specs.clone()).to_string().as_bytes())
        .unwrap();
    let out = proc.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let python: Value = serde_json::from_slice(&out.stdout).unwrap();

    let rust_dir = tempdir().unwrap();
    let settings = Settings {
        dryrun_speed: 0.0,
        dryrun_seed: 2026,
        dryrun_request_rate: 0.5,
        dryrun_cost_usd: 0.25,
        ..Settings::default()
    };
    let backend = DryRunBackend::new(&AgentConfig::default(), &settings, None);
    let mut answers = Map::new();
    for spec in &specs {
        let name = spec["name"].as_str().unwrap();
        let call = call(
            &rust_dir.path().join(name),
            spec["role"].as_str().unwrap(),
            spec["task"].as_str().unwrap(),
            spec["meta"].clone(),
        );
        let result = backend.run(&call, None);
        answers.insert(
            name.to_string(),
            json!({
                "ok": result.ok,
                "data_json": py::dumps(result.data.as_ref().unwrap_or(&Value::Null)),
                "text": result.text,
                "error": result.error,
                "cost_usd": result.cost_usd,
            }),
        );
    }
    let mut files = BTreeMap::new();
    collect_files(rust_dir.path(), rust_dir.path(), &mut files);
    assert_eq!(json!({"answers": answers, "files": files}), python);
}
