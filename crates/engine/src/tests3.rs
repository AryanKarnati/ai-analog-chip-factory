//! The engine's round 4 tests (DESIGN 5.5): rulers, councils, moves, gaps, sealing, holds, limits.

use crate::testkit::*;
use crate::Engine;
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{Attempt, Entry, FOUNDRY_LEASE, OrderStatus, Status, TaskDef};
use factory_core::store::{Find, OrderUpdate, Put};
use factory_core::{Error, Result, util};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::{Path, PathBuf};

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A list of (task, names) pairs, as the tripwire test compares them.
fn tw(pairs: Vec<(&str, Vec<&str>)>) -> IndexMap<String, Vec<String>> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), strs(&v))).collect()
}

/// The stored entry, or a panic when there is none.
fn entry(eng: &Engine, oid: &str, page: &str, key: &str) -> Entry {
    eng.store.latest(oid, page, key).unwrap().unwrap_or_else(|| panic!("no entry {page} {key}"))
}

/// The value of the stored entry, or a panic when there is none.
fn val(eng: &Engine, oid: &str, page: &str, key: &str) -> Value {
    entry(eng, oid, page, key).value
}

fn has_entry(eng: &Engine, oid: &str, page: &str, key: &str) -> bool {
    eng.store.latest(oid, page, key).unwrap().is_some()
}

fn state(eng: &Engine, oid: &str, tid: &str) -> factory_core::contracts::TaskState {
    eng.state(oid, tid).unwrap()
}

fn events(eng: &Engine, oid: &str) -> Vec<factory_core::contracts::Event> {
    eng.store.events(oid, 0, 100_000, false).unwrap()
}

/// The refusal text of a call that must fail as a ValueError (Python's `pytest.raises(ValueError)`).
fn refused<T: Debug>(result: Result<T>) -> String {
    match result {
        Err(Error::Invalid(text)) => text,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Python's json.dumps: what the test files hold.
fn json_dumps(value: &Value) -> String {
    factory_core::py::dumps(value)
}

/// Every file under a folder, at any depth. An empty list when the folder is missing.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(items) = std::fs::read_dir(dir) else { return out };
    for item in items.flatten() {
        let path = item.path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else if path.is_file() {
            out.push(path);
        }
    }
    out
}

/// A maker's answer with the given numbers and nothing else.
fn body(numbers: Value) -> Value {
    json!({"summary": "s", "numbers": numbers, "artifacts": [], "library": [], "requests": [], "tools": [],
           "journal": [], "decision_needed": null})
}

fn post_body(eng: &Engine, oid: &str, tid: &str, loop_id: &str, answer: &Value) {
    let used = state(eng, oid, tid).claim_inputs;
    eng.post(oid, tid, loop_id, None, answer, &used, None, false).unwrap();
}

/// Claims and posts until `tid` is posted. Other tasks claimed on the way are posted with the default answer.
fn claim_post_with(eng: &Engine, oid: &str, tid: &str, value: Value, extra: Value) {
    for _ in 0..500 {
        let got = eng.claim(oid, "loop-01").unwrap().unwrap_or_else(|| panic!("{tid} never became ready"));
        if got == tid {
            post_with(eng, oid, tid, "loop-01", value, extra);
            return;
        }
        post_task(eng, oid, &got);
    }
    panic!("claim_post did not settle");
}

fn claim_post(eng: &Engine, oid: &str, tid: &str) {
    claim_post_with(eng, oid, tid, json!(1), json!({}));
}

/// Gives a task a reason to post again: a council decision that lists it.
fn decide_as(eng: &Engine, oid: &str, tid: &str, reopen: &[&str], choice: &str) {
    let record = json!({"question": "Which way?", "choice": choice, "argument": "It fits.", "reopen": reopen});
    eng.apply_decision(oid, tid, &record).unwrap();
}

fn decide(eng: &Engine, oid: &str, tid: &str, reopen: &[&str]) {
    decide_as(eng, oid, tid, reopen, "wider");
}

/// The moves of a rerun context, found by who moved them and under what key.
fn find_move<'a>(ctx: &'a Value, task: &str, key: &str) -> &'a Value {
    ctx["moved"]
        .as_array()
        .and_then(|moved| moved.iter().find(|m| m["task"] == task && m["key"] == key))
        .unwrap_or_else(|| panic!("no move of {key} by {task}"))
}

fn hold_seconds_left(eng: &Engine, oid: &str) -> f64 {
    let h = eng.holding(oid).expect("the order is held");
    h["until"].as_f64().unwrap() - util::now()
}

#[test]
fn test_checker_registers_a_missing_ruler_once_and_only_for_its_task() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let src = kit.dir.path().join("check_trace.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    assert!(!eng.register_ruler(&oid, "trace-ops", "trace-requirements", &src, "Checks the trace.").unwrap());
    assert!(eng.register_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Checks the trace.").unwrap());
    let e = entry(eng, &oid, "tools", "trace-requirements");
    let v = &e.value;
    assert_eq!(e.author, "checker");
    assert!(v["status"] == "ready" && v["ruler"] == true);
    assert!(v["sha256"].as_str().is_some_and(|s| !s.is_empty()) && v["path"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(v["description"], "Checks the trace.");
    assert_eq!(v["written_for"], "freeze-spec");
    assert_eq!(v["builders"], json!(kit.blueprint.tool_builders("trace-requirements")));
    assert!(!eng.register_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Again.").unwrap());
    assert_eq!(val(eng, &oid, "tools", "trace-requirements")["description"], "Checks the trace.");
    assert!(said(
        eng,
        &oid,
        "The checker of freeze-spec wrote the missing ruler trace-requirements. It is locked from now on.",
    ));
}

#[test]
fn test_council_changes_a_ready_ruler_and_reopens_its_users() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let src = kit.dir.path().join("check_trace.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    // still missing
    assert!(!eng.change_ruler(&oid, "freeze-spec", "check-esd", &src, "x", &json!({"id": 1})).unwrap());
    eng.register_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Checks the trace.").unwrap();
    claim_post(eng, &oid, "trace-ops");
    assert_eq!(state(eng, &oid, "trace-ops").result_version, 1);
    let src2 = kit.dir.path().join("check_trace2.py");
    std::fs::write(&src2, "print('{\"ok\": 1}')\n").unwrap();
    let record = json!({"id": 7, "reopen": ["trace-ops", "no-such-task"]});
    // not in its tools
    assert!(!eng.change_ruler(&oid, "trace-ops", "trace-requirements", &src2, "Stricter.", &record).unwrap());
    assert!(eng.change_ruler(&oid, "freeze-spec", "trace-requirements", &src2, "Stricter.", &record).unwrap());
    let v = val(eng, &oid, "tools", "trace-requirements");
    assert_eq!(v["description"], "Stricter.");
    assert_eq!(v["changed_by"], "council");
    assert_eq!(v["council"], 7);
    assert_eq!(entry(eng, &oid, "tools", "trace-requirements").author, "council");
    assert!(state(eng, &oid, "trace-ops").stale);
    assert!(said(eng, &oid, "The council accepted freeze-spec's change to the ruler trace-requirements."));
    let journal = eng.store.entries(&oid, "journal", Find::default()).unwrap();
    assert!(journal.iter().any(|e| e.value["text"].as_str().is_some_and(|t| t.contains("no-such-task"))));
}

#[test]
fn test_tool_builders_come_from_the_blueprint_key_and_default_to_empty() {
    let bp = Blueprint::load(None).unwrap();
    assert_eq!(bp.tool_builders("read-pdk"), strs(&["flow-check"]));
    assert!(bp.tool_builders("no-such-tool").is_empty());
    let mut raw = bp.raw.clone();
    if let Some(fields) = raw.as_object_mut() {
        fields.remove("toolBuilders");
    }
    assert!(Blueprint::new(raw).unwrap().tool_builders("read-pdk").is_empty());
}

#[test]
fn test_decisions_store_journal_tripwire_and_reopen() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "define-evals");
    let rec = json!({
        "question": "Which pass band?",
        "choice": "widen the band",
        "argument": "Noise is high.",
        "tripwire": "If the noise is above 3 mV, stop.",
        "reopen": ["define-evals", "no-such-task"],
    });
    eng.apply_decision(&oid, "trace-ops", &rec).unwrap();
    let mut second = rec.clone();
    second["choice"] = json!("keep the band");
    eng.apply_decision(&oid, "trace-ops", &second).unwrap();
    let decs = eng.decisions(&oid, "trace-ops").unwrap();
    let choices: Vec<&str> = decs.iter().filter_map(|d| d["choice"].as_str()).collect();
    assert_eq!(choices, ["widen the band", "keep the band"]);
    assert_eq!(entry(eng, &oid, "tests", "trace-ops/decision/1").author, "council");
    assert!(state(eng, &oid, "define-evals").stale);
    let got = eng.tripwires(&oid, &strs(&["trace-ops", "define-evals"])).unwrap();
    assert_eq!(got, tw(vec![("trace-ops", vec!["If the noise is above 3 mV, stop."]), ("define-evals", vec![])]));
    assert!(said(eng, &oid, "The council decided for trace-ops: widen the band."));
    assert!(events(eng, &oid).iter().any(|e| e.kind == "council"));
}

#[test]
fn test_apply_council_journals_the_tripwire_and_stores_no_second_record_with_an_id() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let first = json!({"choice": "more budget", "argument": "x", "id": 5, "tripwire": "Stop if the gain drops."});
    eng.apply_council(&oid, "trace-ops", &first).unwrap();
    assert!(eng.store.council(&oid, None).unwrap().is_empty());
    assert_eq!(eng.tripwires(&oid, &strs(&["trace-ops"])).unwrap(), tw(vec![("trace-ops", vec!["Stop if the gain drops."])]));
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "argument": "y"})).unwrap();
    assert_eq!(eng.store.council(&oid, None).unwrap().len(), 1);
}

#[test]
fn test_summary_and_notes_never_move_a_task() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    // the council asks for a new look at trace-ops, so it is taken again
    decide(eng, &oid, "profile-ranges", &["trace-ops"]);
    take(eng, &oid, "trace-ops");
    let mut ans = answer(eng, &oid, "trace-ops", json!(1), json!({}));
    ans["summary"] = json!("A new summary in other words.");
    ans["numbers"][0]["note"] = json!("checked by hand");
    post_body(eng, &oid, "trace-ops", "loop-01", &ans);
    assert_eq!(val(eng, &oid, "orders", "trace-ops/notes"), json!({"x": "checked by hand"}));
    assert_eq!(val(eng, &oid, "orders", "trace-ops/summary"), json!("A new summary in other words."));
    assert_eq!(state(eng, &oid, "trace-ops").result_version, 1);
}

#[test]
fn test_rung_gaps_measure_an_estimate_and_ignore_ref_and_missing() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    // the estimate is posted first; define-evals may stay on its lease
    take(eng, &oid, "trace-ops");
    post_body(eng, &oid, "trace-ops", "loop-01", &body(json!([
        {"name": "x", "value": 10, "rung": "guess"},
        {"name": "w", "value": 1, "rung": "ref"},
    ])));
    if state(eng, &oid, "define-evals").lease.as_deref() != Some("loop-01") {
        take(eng, &oid, "define-evals");
    }
    post_body(eng, &oid, "define-evals", "loop-01", &body(json!([
        {"name": "x", "value": 12, "rung": "model", "checks": "trace-ops/x"},
        {"name": "z", "value": 3, "rung": "model", "checks": "trace-ops/w"},
        {"name": "q", "value": 3, "rung": "model", "checks": "define-evals/q"},
    ])));
    let gaps = eng.rung_gaps(&oid).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!((&gaps[0]["from"], &gaps[0]["to"], &gaps[0]["count"]), (&json!("guess"), &json!("model"), &json!(1)));
    let want = 2.0 / 12.0;
    assert!((gaps[0]["median"].as_f64().unwrap() - want).abs() < 1e-9);
    assert!((gaps[0]["worst"].as_f64().unwrap() - want).abs() < 1e-9);
    let gap = val(eng, &oid, "tests", "rung-gap/define-evals.x");
    assert_eq!(gap["estimate"], json!({"key": "trace-ops/x", "value": 10, "unit": null}));
    assert_eq!(state(eng, &oid, "define-evals").result_version, 1);
    let profile = eng.inputs_for(&oid, "profile-ranges").unwrap();
    assert!(profile.entries.iter().any(|e| e.key == "rung-gap/define-evals.x"));
}

#[test]
fn test_rerun_context_lists_what_moved_under_a_dependency() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    claim_post_with(eng, &oid, "profile-ranges", json!(7), json!({}));
    // posted, so there is a context
    assert!(eng.rerun_context(&oid, "trace-ops").unwrap().is_some());
    // never posted
    assert!(eng.rerun_context(&oid, "seal-tests").unwrap().is_none());
    let rung = Put { author: "trace-ops", rung: Some("model"), unit: Some("mV"), ..Default::default() };
    kit.store.put_entry(&oid, "orders", "trace-ops/x", &json!(2), rung).unwrap();
    kit.store.put_entry(&oid, "orders", "run-reference/y", &json!(5), Put::by("run-reference")).unwrap();
    let ctx = eng.rerun_context(&oid, "profile-ranges").unwrap().unwrap();
    let x = find_move(&ctx, "trace-ops", "trace-ops/x");
    assert_eq!((&x["old"], &x["new"]), (&json!(1), &json!(2)));
    let y = find_move(&ctx, "run-reference", "run-reference/y");
    assert!(y["old"].is_null());
    assert_eq!(y["new"], 5);
    let numbers: Vec<(&str, &Value)> = ctx["previous"]["numbers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["name"].as_str().unwrap(), &n["value"]))
        .collect();
    assert_eq!(numbers, vec![("x", &json!(7))]);
    assert_eq!(ctx["previous"]["summary"], "profile-ranges made");
}

#[test]
fn test_rerun_context_ignores_summaries_and_compares_artifact_files() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    kit.store.put_entry(&oid, "orders", "trace-ops/summary", &json!("a new summary"), Put::by("trace-ops")).unwrap();
    claim_post_with(eng, &oid, "profile-ranges", json!(7), json!({}));
    kit.store.put_entry(&oid, "orders", "trace-ops/summary", &json!("another summary"), Put::by("trace-ops")).unwrap();
    let ctx = eng.rerun_context(&oid, "profile-ranges").unwrap().unwrap();
    assert!(ctx["moved"].as_array().unwrap().is_empty());
    let files = json!([{"name": "a.gds", "path": "p", "sha256": "1", "bytes": 1}]);
    let same = json!({"files": files});
    assert!(crate::inputs::files_moved(Some(&same), &same).is_none());
    let changed = json!({"files": [{"name": "a.gds", "sha256": "2"}]});
    let moved = crate::inputs::files_moved(Some(&same), &changed);
    assert_eq!(moved, Some((json!([{"name": "a.gds", "sha256": "1"}]), json!([{"name": "a.gds", "sha256": "2"}]))));
}

#[test]
fn test_hold_frees_the_lease_and_waits_then_doubles() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    take(eng, &oid, "trace-ops");
    let tid = "trace-ops";
    let reason = "The model service is out of quota.";
    eng.hold(&oid, tid, "loop-01", reason, None).unwrap();
    let st = state(eng, &oid, tid);
    assert!(st.lease.is_none() && st.run_open && st.tries == 1 && st.status == Status::Ready);
    assert!(eng.claim(&oid, "loop-02").unwrap().is_none());
    let h = eng.holding(&oid).expect("held");
    assert_eq!(h["reason"], reason);
    assert!((hold_seconds_left(eng, &oid) - 60.0).abs() <= 5.0);
    assert_eq!(eng.snapshot(&oid, 0).unwrap()["hold"], h);
    // same reason, same minute: no new event
    eng.hold(&oid, tid, "loop-01", reason, None).unwrap();
    let holds: Vec<_> = events(eng, &oid).into_iter().filter(|e| e.kind == "hold").collect();
    assert_eq!(holds.len(), 1);
    assert!(holds[0].message.ends_with("and goes on by itself."));
    assert!(holds[0].message.contains("The factory waits until"));
    eng.clear_hold(&oid).unwrap();
    assert!(eng.holding(&oid).is_none());
    // tries again now
    assert!(eng.claim(&oid, "loop-02").unwrap().is_some());
    // a hold that follows another doubles
    eng.hold(&oid, tid, "loop-02", reason, None).unwrap();
    assert!((hold_seconds_left(eng, &oid) - 120.0).abs() <= 5.0);
    // a known retry is used, and the later end is kept
    eng.hold(&oid, tid, "loop-02", reason, Some(util::now() + 300.0)).unwrap();
    assert!((hold_seconds_left(eng, &oid) - 300.0).abs() <= 5.0);
    // an earlier end does not shorten the hold
    eng.hold(&oid, tid, "loop-02", reason, Some(util::now() + 30.0)).unwrap();
    assert!((hold_seconds_left(eng, &oid) - 300.0).abs() <= 5.0);
    eng.set_order_status(&oid, OrderStatus::Paused, "").unwrap();
    assert!(eng.holding(&oid).is_none());
}

#[test]
fn test_order_spend_limit_parks_the_order_and_resume_doubles_it() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let mut cfg = eng.order_settings(&oid).unwrap();
    cfg.order_cap_usd = 1.0;
    eng.update_order_settings(&oid, &cfg).unwrap();
    eng.add_spend(&oid, "trace-ops", 1.5, true).unwrap();
    assert!(eng.claim(&oid, "loop-01").unwrap().is_none());
    let order = eng.orders().unwrap().into_iter().next().expect("the order");
    assert_eq!(order.status, OrderStatus::Parked);
    assert_eq!(
        order.note.as_deref(),
        Some("This order has spent $1.50 on AI agents, its limit. Resume it to double the limit."),
    );
    let limit_lines = messages(eng, &oid).iter().filter(|m| m.contains("on AI agents, its limit")).count();
    assert_eq!(limit_lines, 1);
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    assert_eq!(eng.order_settings(&oid).unwrap().order_cap_usd, 2.0);
    assert!(eng.claim(&oid, "loop-01").unwrap().is_some());
}

#[test]
fn test_update_order_settings_refuses_a_finished_order_and_logs_the_change() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let cfg = eng.order_settings(&oid).unwrap();
    eng.update_order_settings(&oid, &cfg).unwrap();
    assert!(said(eng, &oid, "The order's settings were changed. New runs use them."));
    let finished = OrderUpdate { status: Some(OrderStatus::Finished), ..Default::default() };
    kit.store.update_order(&oid, finished).unwrap();
    assert!(refused(eng.update_order_settings(&oid, &cfg)).contains("finished"));
}

#[test]
fn test_signing_needs_a_name_and_files_are_recorded() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    drive_until(eng, &oid, &[], &[]);
    assert!(refused(eng.sign(&oid, "sign-access", "   ", "", None, None)).contains("A signature needs a name."));
    eng.sign(&oid, "sign-access", "  Ada  ", "ok", None, None).unwrap();
    let sig = val(eng, &oid, "orders", "sign-access/signature");
    assert_eq!(sig["signer"], "Ada");
    assert_eq!(sig["files"], json!([]));
    let cov = eng.covers(&oid, "sign-access").unwrap();
    let tasks: Vec<&str> = cov.iter().filter_map(|c| c["task"].as_str()).collect();
    assert_eq!(tasks, ["survey-prior"]);
    assert_eq!(cov[0]["files"], json!([]));
}

#[test]
fn test_a_need_posted_again_while_the_person_read_refuses_the_signature() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    drive_until(eng, &oid, &[], &[]);
    assert_eq!(state(eng, &oid, "sign-access").status, Status::Person);
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "reopen": ["survey-prior"]})).unwrap();
    take(eng, &oid, "survey-prior");
    post_with(eng, &oid, "survey-prior", "loop-01", json!(2), json!({}));
    assert_eq!(state(eng, &oid, "sign-access").status, Status::Person);
    let shown_1 = versions(&[("survey-prior", 1)]);
    let text = refused(eng.sign(&oid, "sign-access", "Ada", "", Some(&shown_1), None));
    assert_eq!(text, "survey-prior was posted again while you were reading. Look at what changed, then sign.");
    let shown_none = versions(&[]);
    let text = refused(eng.sign(&oid, "sign-access", "Ada", "", Some(&shown_none), None));
    assert!(text.contains("survey-prior was posted again"));
    assert!(!has_entry(eng, &oid, "orders", "sign-access/signature"));
    assert_eq!(state(eng, &oid, "sign-access").status, Status::Person);
    let shown_2 = versions(&[("survey-prior", 2)]);
    eng.sign(&oid, "sign-access", "Ada", "", Some(&shown_2), None).unwrap();
    assert_eq!(val(eng, &oid, "orders", "sign-access/signature")["covers"], json!({"survey-prior": 2}));
}

#[test]
fn test_open_request_gives_needs_only_to_a_block() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    eng.open_request(&oid, "trace-ops", "answer", "Need a value", "What is the value?", None).unwrap();
    eng.open_request(&oid, "trace-ops", "block", "Need a block", "A block is needed.", None).unwrap();
    let defs = eng.task_defs(&oid).unwrap();
    let lab = |name: &str| -> TaskDef { defs.values().find(|t| t.dynamic && t.name == name).cloned().expect("a lab task") };
    let value = lab("Lab: Need a value");
    assert!(value.needs.is_empty() && value.uses.is_empty());
    let block = lab("Lab: Need a block");
    assert_eq!(block.needs, strs(&["sign-access"]));
    assert_eq!(block.uses, strs(&["pick-process"]));
}

#[test]
fn test_a_lab_task_reads_the_order_journal_and_others_read_only_their_deps() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    eng.journal(&oid, "trace-ops", "The gain drops above 40 C.", "finding").unwrap();
    eng.journal(&oid, "trace-ops", "Tripwire text.", "tripwire").unwrap();
    eng.open_request(&oid, "trace-ops", "answer", "Need a value", "What is the value?", None).unwrap();
    let lab = eng.task_defs(&oid).unwrap().values().find(|t| t.dynamic).map(|t| t.id.clone()).expect("a lab task");
    let texts = journal_entry_texts(&eng.inputs_for(&oid, &lab).unwrap().entries);
    assert!(texts.contains(&"The gain drops above 40 C.".to_string()) && texts.contains(&"Tripwire text.".to_string()));
    let plain = journal_entry_texts(&eng.inputs_for(&oid, "profile-ranges").unwrap().entries);
    assert!(!plain.contains(&"The gain drops above 40 C.".to_string()));
}

/// The texts of the journal entries in a list of inputs.
fn journal_entry_texts(entries: &[Entry]) -> Vec<String> {
    entries.iter().filter(|e| e.page == "journal").filter_map(|e| e.value["text"].as_str().map(String::from)).collect()
}

#[test]
fn test_a_reset_time_in_the_past_still_waits() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().expect("a task");
    eng.hold(&oid, &tid, "loop-01", "Limit.", Some(util::now() - 5.0)).unwrap();
    let until = eng.holding(&oid).expect("held")["until"].as_f64().unwrap();
    assert!(until >= util::now() + 55.0);
    assert!(eng.claim(&oid, "loop-01").unwrap().is_none());
}

#[test]
fn test_a_wait_that_ends_on_another_day_says_which() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().expect("a task");
    let until = util::now() + 3.0 * 86400.0;
    eng.hold(&oid, &tid, "loop-01", "Limit.", Some(until)).unwrap();
    let msg = events(eng, &oid).into_iter().filter(|e| e.kind == "hold").last().expect("a hold line").message;
    let at = chrono::DateTime::from_timestamp(until as i64, 0).unwrap().with_timezone(&chrono::Local);
    assert!(msg.contains(&at.format("%H:%M on %a %d %b").to_string()), "{msg}");
}

#[test]
fn test_order_settings_arrive_as_an_object() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let mut cfg = eng.order_settings(&oid).unwrap();
    cfg.cap_usd = 9.5;
    eng.update_order_settings(&oid, &cfg).unwrap();
    assert_eq!(eng.order_settings(&oid).unwrap().cap_usd, 9.5);
}

#[test]
fn test_a_rerun_does_not_list_its_own_journal_as_a_move() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    take(eng, &oid, "seal-tests");
    let journal = json!({"journal": [{"finding": "a finding", "rerun": null}]});
    try_post(eng, &oid, "seal-tests", "loop-01", json!(1), journal, None).unwrap();
    eng.journal(&oid, "seal-tests", "a later note", "finding").unwrap();
    let ctx = eng.rerun_context(&oid, "seal-tests").unwrap().unwrap();
    assert!(ctx["moved"].as_array().unwrap().is_empty());
}

#[test]
fn test_a_reopened_task_keeps_the_reason_until_it_posts() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    claim_post(eng, &oid, "fold-weights");
    decide(eng, &oid, "profile-ranges", &["fold-weights", "no-such-task"]);
    let why = json!({"by": "profile-ranges", "question": "Which way?", "choice": "wider", "argument": "It fits.",
                     "ruler": null});
    assert_eq!(state(eng, &oid, "fold-weights").status, Status::Ready);
    assert_eq!(eng.rerun_context(&oid, "fold-weights").unwrap().unwrap()["reopened"], json!([why]));
    assert_eq!(eng.snapshot(&oid, 0).unwrap()["tasks"]["fold-weights"]["reopened"], json!([why]));
    claim_post(eng, &oid, "fold-weights");
    let ctx = eng.rerun_context(&oid, "fold-weights").unwrap().unwrap();
    assert_eq!(ctx["reopened"], json!([]));
    assert!(!state(eng, &oid, "fold-weights").stale);
}

#[test]
fn test_a_reason_that_comes_during_a_run_is_not_lost() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    claim_post(eng, &oid, "fold-weights");
    decide_as(eng, &oid, "profile-ranges", &["fold-weights"], "first");
    // this run has read the first reason
    take(eng, &oid, "fold-weights");
    decide_as(eng, &oid, "profile-ranges", &["fold-weights"], "second");
    assert!(eng.restart_requested(&oid, "fold-weights").unwrap());
    // it posts without having read the second
    post_task(eng, &oid, "fold-weights");
    let st = state(eng, &oid, "fold-weights");
    let choices: Vec<&str> = st.reopened.iter().filter_map(|r| r["choice"].as_str()).collect();
    assert!(st.stale && choices == ["second"]);
    take(eng, &oid, "fold-weights");
    decide_as(eng, &oid, "profile-ranges", &["fold-weights"], "third");
    // the loop starts over and reads them all
    eng.begin_rerun(&oid, "fold-weights").unwrap();
    post_task(eng, &oid, "fold-weights");
    assert_eq!(state(eng, &oid, "fold-weights").status, Status::Done);
}

#[test]
fn test_what_the_council_cannot_reopen() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    claim_post(eng, &oid, "trace-ops");
    // not at work: it reopens like any other
    decide(eng, &oid, "trace-ops", &["trace-ops"]);
    take(eng, &oid, "trace-ops");
    decide(eng, &oid, "trace-ops", &["trace-ops"]);
    assert!(!eng.restart_requested(&oid, "trace-ops").unwrap());
    assert_eq!(state(eng, &oid, "trace-ops").reopened.len(), 1);
    post_task(eng, &oid, "trace-ops");

    drive_until(eng, &oid, &["sign-access", "sign-tapeout"], &["foundry-accept"]);
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    decide(eng, &oid, "trace-ops", &["foundry-accept"]);
    let st = state(eng, &oid, "foundry-accept");
    assert_eq!(st.lease.as_deref(), Some(FOUNDRY_LEASE));
    assert!(st.reopened.is_empty() && !st.restart);
}

#[test]
fn test_a_rejection_tells_finish_gdsii_and_the_person_why() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    drive_until(eng, &oid, &["sign-access", "sign-tapeout"], &["foundry-accept"]);
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    eng.foundry_result(&oid, "foundry-accept", false, "The seal ring is open.", None, false).unwrap();
    for tid in ["finish-gdsii", "sign-tapeout"] {
        let reopened = state(eng, &oid, tid).reopened;
        assert_eq!(reopened.len(), 1, "{tid}");
        assert_eq!(reopened[0]["by"], "foundry-accept");
        assert_eq!(reopened[0]["argument"], "The seal ring is open.");
    }
    work(eng, &oid, &[]);
    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    let st = state(eng, &oid, "sign-tapeout");
    assert!(st.reopened.is_empty() && st.status == Status::Done);
}

#[test]
fn test_the_last_posts_attempt_is_kept_and_a_held_post_says_so() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    assert!(eng.last_post(&oid, "trace-ops").unwrap().is_none());
    take(eng, &oid, "trace-ops");
    let a = kit.store.start_attempt(&Attempt::new(&oid, "trace-ops", 1, 0, "maker", "somewhere")).unwrap();
    let ans = answer(eng, &oid, "trace-ops", json!(1), json!({}));
    eng.post(&oid, "trace-ops", "loop-01", Some(a), &ans, &IndexMap::new(), None, false).unwrap();
    assert_eq!(eng.last_post(&oid, "trace-ops").unwrap().expect("a post").workdir, "somewhere");
    decide(eng, &oid, "profile-ranges", &["trace-ops"]);
    take(eng, &oid, "trace-ops");
    eng.post(&oid, "trace-ops", "loop-01", Some(a), &ans, &IndexMap::new(), None, true).unwrap();
    assert!(said(eng, &oid, "trace-ops still holds: its earlier result passed its test on the numbers as they are now."));
    assert_eq!(state(eng, &oid, "trace-ops").result_version, 1);
}

#[test]
fn test_a_voided_try_counts_but_journals_and_tests_nothing() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().expect("a task");
    let outcome = eng.fail_try(&oid, &tid, "loop-01", "a maker read the hidden test", None, "void").unwrap();
    assert_eq!(outcome, "retry");
    let st = state(eng, &oid, &tid);
    assert!(st.tries == 2 && st.last_outcome.as_deref() == Some("fail"));
    let case_prefix = format!("{tid}/case/");
    let find = Find { prefix: Some(&case_prefix), include_hidden: true, ..Default::default() };
    assert!(eng.store.entries(&oid, "tests", find).unwrap().is_empty());
    let own = eng.store.entries(&oid, "journal", Find { author: Some(&tid), ..Default::default() }).unwrap();
    assert!(!own.iter().any(|e| e.value.get("text").and_then(Value::as_str) == Some("a maker read the hidden test")));
    let last = events(eng, &oid).pop().expect("a line");
    assert_eq!(last.kind, "fail");
    assert_eq!(last.message, format!("{tid} broke a rule on try 1, so the try was voided."));
}

#[test]
fn test_asked_for_lists_each_request_with_its_lab_task_status() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    eng.open_request(&oid, "set-targets", "block", "Need a bias block", "A bias stage.", None).unwrap();
    eng.open_request(&oid, "set-targets", "answer", "Need a value", "What is the value?", None).unwrap();
    assert_eq!(
        eng.asked_for(&oid, "set-targets").unwrap(),
        strs(&["Q-24: Need a bias block (lab-q24, blocked)", "Q-25: Need a value (lab-q25, ready)"]),
    );
    eng.open_request(&oid, "lab-q25", "answer", "A lab's own question", "detail", None).unwrap();
    assert_eq!(eng.asked_for(&oid, "lab-q25").unwrap(), strs(&["Q-26: A lab's own question (noted)"]));
    take(eng, &oid, "lab-q25");
    post_task(eng, &oid, "lab-q25");
    assert_eq!(eng.asked_for(&oid, "lab-q25").unwrap(), strs(&["Q-26: A lab's own question (noted)"]));
    assert_eq!(eng.asked_for(&oid, "set-targets").unwrap()[1], "Q-25: Need a value (lab-q25, done)");
}

#[test]
fn test_a_task_gets_at_most_four_lab_tasks_from_its_requests() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    for word in ["one", "two", "three", "four"] {
        eng.open_request(&oid, "set-targets", "answer", &format!("Need {word}"), "detail", None).unwrap();
    }
    let n = eng.task_defs(&oid).unwrap().len();
    let key = eng.open_request(&oid, "set-targets", "answer", "Need five", "detail", None).unwrap();
    assert_eq!(key, "Q-28");
    assert_eq!(eng.task_defs(&oid).unwrap().len(), n);
    let row = val(eng, &oid, "requests", &key);
    assert_eq!(row["status"], "noted");
    assert!(row["lab_task"].is_null());
    assert_eq!(
        events(eng, &oid).last().unwrap().message,
        "set-targets asked for Need five. It already has 4 lab tasks, so this is only noted on the requests page.",
    );
    assert_eq!(eng.asked_for(&oid, "set-targets").unwrap().last().unwrap(), "Q-28: Need five (noted)");
}

#[test]
fn test_a_request_is_the_same_whatever_its_capitals_spaces_or_punctuation() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    assert_eq!(eng.open_request(&oid, "set-targets", "block", "Need a bias block!", "A bias stage.", None).unwrap(), "Q-24");
    assert_eq!(eng.open_request(&oid, "set-targets", "block", "need a  bias-block", "other", None).unwrap(), "Q-24");
    let rows = kit.store.entries(&oid, "requests", Find::default()).unwrap();
    assert_eq!(rows.len(), kit.blueprint.req_ids().len() + 1);
}

#[test]
fn test_a_lab_task_gets_the_tools_its_kind_needs() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    eng.open_request(&oid, "set-targets", "block", "Need a block", "A block.", None).unwrap();
    eng.open_request(&oid, "set-targets", "answer", "Need an answer", "An answer.", None).unwrap();
    eng.open_request(&oid, "set-targets", "tool", "Need a tool", "A tool.", None).unwrap();
    eng.open_request(&oid, "set-targets", "test", "Need a test", "A test.", None).unwrap();
    let got: BTreeMap<String, Vec<String>> = eng
        .task_defs(&oid)
        .unwrap()
        .values()
        .filter(|t| t.dynamic)
        .map(|t| (t.name.clone(), t.tools.clone()))
        .collect();
    let want: BTreeMap<String, Vec<String>> = [
        ("Lab: Need a block", vec!["spice-optimize", "run-corners"]),
        ("Lab: Need an answer", vec!["search-papers"]),
        ("Lab: Need a tool", vec![]),
        ("Lab: Need a test", vec![]),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), strs(&v)))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn test_a_lab_task_first_post_marks_its_request_done_without_making_anything_stale() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    take(eng, &oid, "trace-ops");
    post_task(eng, &oid, "trace-ops");
    eng.open_request(&oid, "trace-ops", "answer", "Need a value", "What is the value?", None).unwrap();
    assert_eq!(val(eng, &oid, "requests", "Q-24")["status"], "open");
    take(eng, &oid, "lab-q24");
    post_task(eng, &oid, "lab-q24");
    assert_eq!(val(eng, &oid, "requests", "Q-24")["status"], "done");
    let stale: Vec<String> = events(eng, &oid).into_iter().filter(|e| e.kind == "stale").map(|e| e.message).collect();
    assert_eq!(stale, strs(&["lab-q24 moved. trace-ops reruns on the real numbers."]));
}
