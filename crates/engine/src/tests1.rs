//! Tests of orders, leases, posts, the council, requests, signatures and the foundry (tests/test_engine.py, lines 113 to 633).

use crate::testkit::*;
use crate::Engine;
use factory_core::Error;
use factory_core::contracts::{Attempt, FOUNDRY_LEASE, OrderStatus, Settings, Status, Step, TaskState};
use factory_core::store::{OrderUpdate, Put};
use factory_core::Result;
use std::time::Duration;
use factory_core::store::Find;
use factory_core::util::now;
use indexmap::IndexMap;
use serde_json::json;
use std::collections::BTreeSet;

fn state(eng: &Engine, oid: &str, tid: &str) -> TaskState {
    eng.state(oid, tid).unwrap()
}

fn set<S: AsRef<str>>(items: &[S]) -> BTreeSet<String> {
    items.iter().map(|s| s.as_ref().to_string()).collect()
}

fn close(got: f64, want: f64) {
    assert!((got - want).abs() <= 1e-9 * want.abs().max(1.0), "{got} != {want}");
}

/// The result must be a refusal (Python's ValueError) whose text holds `text`.
fn assert_refused<T: std::fmt::Debug>(result: factory_core::Result<T>, text: &str) {
    match result {
        Err(Error::Invalid(t)) => assert!(t.contains(text), "{t} does not hold {text}"),
        other => panic!("expected a refusal with {text:?}, got {other:?}"),
    }
}

fn author_entries(eng: &Engine, oid: &str, page: &str, author: &str) -> Vec<factory_core::contracts::Entry> {
    eng.store.entries(oid, page, Find { author: Some(author), ..Default::default() }).unwrap()
}

fn council_last(eng: &Engine, oid: &str, tid: &str) -> serde_json::Value {
    eng.store.council(oid, Some(tid)).unwrap().last().cloned().unwrap()
}

fn council_decide(eng: &Engine, oid: &str, tid: &str, choice: &str, reopen: &[&str]) {
    let decision = json!({"choice": choice, "reopen": reopen});
    eng.apply_council(oid, tid, &decision).unwrap();
}

fn snap(eng: &Engine, oid: &str) -> serde_json::Value {
    eng.snapshot(oid, 0).unwrap()
}

#[test]
fn test_fresh_order_has_seven_ready_and_nothing_active() {
    let eng = eng();
    let oid = new_order(&eng);
    assert_eq!(set(&eng.ready_list(&oid).unwrap()), set(&FIRST_SEVEN));
    let counts = snap(&eng, &oid)["counts"].clone();
    assert_eq!(counts, json!({"done": 0, "active": 0, "ready": 7, "blocked": 58, "person": 0}));
    assert!(said(&eng, &oid, "trace-ops is ready: everything it needs is on the pages."));
}

#[test]
fn test_claim_follows_rank_and_paused_claims_nothing() {
    let eng = eng();
    let oid = new_order(&eng);
    let ready = eng.ready_list(&oid).unwrap();
    assert_eq!(eng.claim(&oid, "loop-01").unwrap(), Some(ready[0].clone()));
    let got: Vec<Option<String>> = (0..6).map(|_| eng.claim(&oid, "loop-02").unwrap()).collect();
    let want: Vec<Option<String>> = ready[1..].iter().cloned().map(Some).collect();
    assert_eq!(got, want);
    assert_eq!(eng.claim(&oid, "loop-03").unwrap(), None);

    eng.set_order_status(&oid, OrderStatus::Paused, "").unwrap();
    assert_eq!(eng.open_orders().unwrap(), vec![oid.clone()]);
    assert!(eng.running_orders().unwrap().is_empty());
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    assert_eq!(eng.running_orders().unwrap(), vec![oid.clone()]);
}

#[test]
fn test_person_task_is_never_claimed() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "survey-prior");
    post_task(&eng, &oid, "survey-prior");
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Person);
    while let Some(tid) = eng.claim(&oid, "loop-02").unwrap() {
        assert_ne!(tid, "sign-access");
        post_with(&eng, &oid, &tid, "loop-02", json!(1), json!({}));
    }
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Person);
}

#[test]
fn test_heartbeat_wrong_loop_false_and_expiry_keeps_try_number() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    assert!(!eng.heartbeat(&oid, &tid, "loop-02", Step::Make, Some(0.5)).unwrap());
    assert!(eng.heartbeat(&oid, &tid, "loop-01", Step::Make, Some(0.5)).unwrap());
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "a case", None, "case").unwrap(), "retry");
    assert_eq!(state(&eng, &oid, &tid).tries, 2);

    let mut st = state(&eng, &oid, &tid);
    st.lease_expires = Some(now() - 1.0);
    eng.store.save_state(&st).unwrap();
    eng.refresh(&oid).unwrap();
    assert_eq!(state(&eng, &oid, &tid).status, Status::Ready);
    assert!(said(&eng, &oid, &format!("The lease on {tid} ran out. Another loop will take it.")));

    assert_eq!(eng.claim(&oid, "loop-02").unwrap(), Some(tid.clone()));
    assert_eq!(state(&eng, &oid, &tid).tries, 2);
    assert_eq!(state(&eng, &oid, &tid).lease.as_deref(), Some("loop-02"));
}

#[test]
fn test_post_without_the_lease_raises() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let ans = answer(&eng, &oid, &tid, json!(1), json!({}));
    let result = eng.post(&oid, &tid, "loop-02", None, &ans, &IndexMap::new(), None, false);
    assert!(matches!(result, Err(Error::LeaseLost(_))));
}

#[test]
fn test_post_survey_prior_waits_sign_access_and_unlocks_cost_schedule() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "survey-prior");
    post_task(&eng, &oid, "survey-prior");
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Person);
    assert_eq!(state(&eng, &oid, "cost-schedule").status, Status::Ready);
    assert!(said(&eng, &oid, "sign-access is waiting for a person."));
    assert!(said(&eng, &oid, "cost-schedule is ready: everything it needs is on the pages."));
}

#[test]
fn test_soft_use_reruns_a_posted_dependent() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &["physics-budget"]);
    assert_eq!(state(&eng, &oid, "set-targets").status, Status::Done);
    assert_eq!(state(&eng, &oid, "physics-budget").status, Status::Active);

    post_task(&eng, &oid, "physics-budget");
    let st = state(&eng, &oid, "set-targets");
    assert!(st.stale && st.status == Status::Ready);
    assert!(said(&eng, &oid, "physics-budget moved. set-targets reruns on the real numbers."));
}

#[test]
fn test_soft_use_restarts_an_active_dependent() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &["physics-budget", "set-targets"]);
    assert_eq!(state(&eng, &oid, "set-targets").status, Status::Active);
    assert!(!eng.restart_requested(&oid, "set-targets").unwrap());

    post_task(&eng, &oid, "physics-budget");
    assert!(eng.restart_requested(&oid, "set-targets").unwrap());
    assert!(said(&eng, &oid, "physics-budget landed. set-targets reruns on the real numbers."));
    eng.begin_rerun(&oid, "set-targets").unwrap();
    assert!(!eng.restart_requested(&oid, "set-targets").unwrap());
}

#[test]
fn test_identical_repost_bumps_nothing_changed_number_does() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &[]);
    let rv = state(&eng, &oid, "trace-ops").result_version;
    council_decide(&eng, &oid, "trace-ops", "more budget", &["trace-ops"]);
    take(&eng, &oid, "trace-ops");
    post_task(&eng, &oid, "trace-ops");
    assert_eq!(state(&eng, &oid, "trace-ops").result_version, rv);
    assert!(!state(&eng, &oid, "set-targets").stale);

    council_decide(&eng, &oid, "trace-ops", "more budget", &["trace-ops"]);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(2), json!({}));
    assert_eq!(state(&eng, &oid, "trace-ops").result_version, rv + 1);
    let st = state(&eng, &oid, "set-targets");
    assert!(st.stale && st.status == Status::Ready);
}

#[test]
fn test_write_to_a_page_not_owned_is_refused() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "define-evals"); // writes only the tests page
    let bad = json!({"numbers": [{"name": "x", "value": 1, "page": "orders"}]});
    post_with(&eng, &oid, "define-evals", "loop-01", json!(1), bad); // orders is not its page: refused
    assert_eq!(state(&eng, &oid, "define-evals").result_version, 1); // first post is still a post
    assert!(eng.store.latest(&oid, "orders", "define-evals/x").unwrap().is_none());
    assert!(said(&eng, &oid, "define-evals tried to write to the orders page, which it does not own. The write was refused."));
}

#[test]
fn test_library_offer_lands_with_the_task_rung() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    council_decide(&eng, &oid, "mvm-circuit", "more budget", &["mvm-circuit"]);
    take(&eng, &oid, "mvm-circuit");
    let extra = json!({"library": [{"name": "mvm-block", "description": "A matrix-vector block.", "files": []}]});
    post_with(&eng, &oid, "mvm-circuit", "loop-01", json!(1), extra);
    let lib = eng.store.latest(&oid, "library", "mvm-block").unwrap().unwrap();
    assert_eq!(lib.value["task"], "mvm-circuit");
    let rung = eng.task_def(&oid, "mvm-circuit").unwrap().rung;
    assert_eq!(rung.as_deref(), Some("spice"));
    assert_eq!(lib.value["rung"], "spice");
    assert_eq!(lib.rung.as_deref(), Some("spice"));
}

#[test]
fn test_a_listed_folder_stands_for_the_files_in_it() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("approach");
    for (name, text) in [("outputs/run.py", "r"), ("outputs/traces/a.npz", "a"), ("outputs/traces/deep/b.npz", "b"),
                         ("outputs/traces/.hidden", "h"), ("outputs/traces/__pycache__/c.pyc", "c"), ("inputs/order.json", "{}")] {
        std::fs::create_dir_all(folder.join(name).parent().unwrap()).unwrap();
        std::fs::write(folder.join(name), text).unwrap();
    }
    std::fs::write(dir.path().join("secret"), "s").unwrap();
    std::os::unix::fs::symlink(dir.path().join("secret"), folder.join("outputs/traces/link")).unwrap();
    std::fs::create_dir_all(folder.join("outputs/many")).unwrap();
    for i in 0..=500 {
        std::fs::write(folder.join(format!("outputs/many/{i}")), "").unwrap();
    }
    council_decide(&eng, &oid, "mvm-circuit", "more budget", &["mvm-circuit"]);
    take(&eng, &oid, "mvm-circuit");
    let extra = json!({
        "artifacts": ["outputs/run.py", "outputs/traces/", "outputs/traces/a.npz", "outputs/many", ".", "..", "outputs/none"],
        "library": [{"name": "mvm-block", "description": "A block.", "files": ["outputs/traces"]}],
    });
    try_post(&eng, &oid, "mvm-circuit", "loop-01", json!(1), extra, Some(&folder)).unwrap();

    let names = |value: &serde_json::Value| -> Vec<String> {
        value["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect()
    };
    let d = eng.task_def(&oid, "mvm-circuit").unwrap();
    let home = crate::core::default_page(&d).unwrap();
    let kept = eng.store.latest(&oid, home, "mvm-circuit/artifacts").unwrap().unwrap();
    assert_eq!(names(&kept.value), ["outputs/run.py", "outputs/traces/a.npz", "outputs/traces/deep/b.npz"]);
    let block = eng.store.latest(&oid, "library", "mvm-block").unwrap().unwrap();
    assert_eq!(names(&block.value), ["outputs/traces/a.npz", "outputs/traces/deep/b.npz"]);
    assert!(said(&eng, &oid, "mvm-circuit listed outputs/many, a folder of more than 500 files. It was not kept."));
    for gone in [".", "..", "outputs/none"] {
        let text = format!("mvm-circuit listed {gone}, which is missing or outside its folder. It was skipped.");
        assert!(said(&eng, &oid, &text), "{gone}");
    }
}

#[test]
fn test_a_library_block_keeps_its_files_and_a_changed_file_is_a_move() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("approach");
    std::fs::create_dir_all(&folder).unwrap();
    let offer = json!({"library": [{"name": "mvm-block", "description": "A block.",
                                    "files": ["cell.sp", "gone.sp", "../f.sqlite"]}]});
    let offer_again = |text: &str| {
        std::fs::write(folder.join("cell.sp"), text).unwrap();
        council_decide(&eng, &oid, "mvm-circuit", "more budget", &["mvm-circuit"]);
        take(&eng, &oid, "mvm-circuit");
        try_post(&eng, &oid, "mvm-circuit", "loop-01", json!(1), offer.clone(), Some(&folder)).unwrap();
        let lib = eng.store.latest(&oid, "library", "mvm-block").unwrap().unwrap();
        (lib, state(&eng, &oid, "mvm-circuit").result_version)
    };

    let (first, v1) = offer_again("* one");
    let files = first.value["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let kept = &files[0];
    assert_eq!(kept["name"], "cell.sp");
    let kept_path = eng.runs_dir.join(&oid).join(kept["path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(kept_path).unwrap(), "* one");
    assert!(said(&eng, &oid, "mvm-circuit listed gone.sp, which is missing or outside its folder. It was skipped."));
    let (same, v2) = offer_again("* one");
    assert_eq!((same.version, v2), (first.version, v1));
    let (changed, v3) = offer_again("* two");
    assert_eq!(changed.version, first.version + 1);
    assert_eq!(v3, v1 + 1);
}

#[test]
fn test_a_block_name_cannot_reach_another_tasks_entry() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &["kv-circuit"]);
    let before = eng.store.latest(&oid, "library", "lab-kv/x").unwrap().unwrap();
    let extra = json!({"library": [{"name": "lab-kv/x", "description": "not mine", "files": []},
                                   {"name": "kv-cell", "description": "mine"}]});
    post_with(&eng, &oid, "kv-circuit", "loop-01", json!(1), extra);
    assert_eq!(eng.store.latest(&oid, "library", "lab-kv/x").unwrap().unwrap(), before);
    let cell = eng.store.latest(&oid, "library", "kv-cell").unwrap().unwrap();
    assert_eq!(cell.value["files"], json!([]));
    assert!(said(&eng, &oid, "kv-circuit used a block name that is not allowed: lab-kv/x."));
}

#[test]
fn test_artifacts_are_content_addressed() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &[]);
    let dir = tempfile::tempdir().unwrap();
    let approach = dir.path().join("approach");
    std::fs::create_dir_all(&approach).unwrap();
    std::fs::write(approach.join("out.txt"), "hello").unwrap();
    let artifacts = json!({"artifacts": ["out.txt"]});
    council_decide(&eng, &oid, "trace-ops", "more budget", &["trace-ops"]);
    take(&eng, &oid, "trace-ops");
    try_post(&eng, &oid, "trace-ops", "loop-01", json!(1), artifacts.clone(), Some(&approach)).unwrap();
    let first = eng.store.latest(&oid, "orders", "trace-ops/artifacts").unwrap().unwrap().value["files"][0].clone();
    let first_path = first["path"].as_str().unwrap().to_string();
    assert!(first_path.starts_with("pages/trace-ops/") && first_path.ends_with("/out.txt"));
    assert_eq!(std::fs::read_to_string(eng.runs_dir.join(&oid).join(&first_path)).unwrap(), "hello");

    council_decide(&eng, &oid, "trace-ops", "more budget", &["trace-ops"]);
    take(&eng, &oid, "trace-ops");
    try_post(&eng, &oid, "trace-ops", "loop-01", json!(1), artifacts, Some(&approach)).unwrap();
    let again = eng.store.latest(&oid, "orders", "trace-ops/artifacts").unwrap().unwrap().value["files"][0].clone();
    assert_eq!(again["path"], first["path"]);

    council_decide(&eng, &oid, "trace-ops", "more budget", &["trace-ops"]);
    take(&eng, &oid, "trace-ops");
    let escape = json!({"artifacts": ["../escape.txt"]});
    try_post(&eng, &oid, "trace-ops", "loop-01", json!(1), escape, Some(&approach)).unwrap();
    assert!(messages(&eng, &oid).iter().any(|m| m.contains("trace-ops listed ../escape.txt")));
}

#[test]
fn test_fail_try_retries_then_asks_the_council() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let mut results = Vec::new();
    for i in 0..3 {
        results.push(eng.fail_try(&oid, &tid, "loop-01", &format!("case {i}"), None, "case").unwrap());
    }
    assert_eq!(results, ["retry", "retry", "council"]);
    assert!(eng.store.latest(&oid, "tests", &format!("{tid}/case/1")).unwrap().is_some());
    let texts: Vec<String> = author_entries(&eng, &oid, "journal", &tid)
        .iter()
        .map(|e| e.value["text"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(texts.iter().any(|t| t == "case 0"));
}

#[test]
fn test_spend_over_the_cap_goes_to_the_council() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    eng.add_spend(&oid, &tid, 5.0, true).unwrap();
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "too dear", None, "case").unwrap(), "council");
}

#[test]
fn test_add_spend_never_raises_for_a_valid_task_without_a_lease() {
    let eng = eng();
    let oid = new_order(&eng);
    // every task of the order, whatever its status: ready, blocked, person, unclaimed
    let ids: Vec<String> = eng.task_defs(&oid).unwrap().keys().cloned().collect();
    for tid in &ids {
        eng.add_spend(&oid, tid, 0.1, true).unwrap();
    }
    close(eng.spent(&oid).unwrap(), 0.1 * 65.0);

    // a leased task, then the lease goes back: spend still lands. The claim opens a new run, so this
    // run's spend starts at 0; the total keeps the 0.1 spent before it.
    take(&eng, &oid, "trace-ops");
    eng.add_spend(&oid, "trace-ops", 0.25, true).unwrap();
    eng.release(&oid, "trace-ops", "loop-01", "").unwrap();
    eng.add_spend(&oid, "trace-ops", 0.5, true).unwrap();
    let st = state(&eng, &oid, "trace-ops");
    close(st.spent_usd, 0.25 + 0.5);
    close(st.spent_total_usd, 0.1 + 0.25 + 0.5);

    // a finished task (a council or checker call can finish after the post); the run continues, no reset
    work(&eng, &oid, &[]);
    eng.add_spend(&oid, "trace-ops", 1.0, true).unwrap();
    let st = state(&eng, &oid, "trace-ops");
    assert_eq!(st.status, Status::Done);
    close(st.spent_usd, 0.25 + 0.5 + 1.0);
    close(st.spent_total_usd, 0.1 + 0.25 + 0.5 + 1.0);
    close(eng.spent(&oid).unwrap(), 0.1 * 64.0 + 0.1 + 0.25 + 0.5 + 1.0);
}

#[test]
fn test_add_spend_on_a_dynamic_lab_task() {
    let eng = eng();
    let oid = new_order(&eng);
    let key = eng.open_request(&oid, "set-targets", "block", "Need a bias block", "A bias stage.", None).unwrap();
    let lab = format!("lab-q{}", key[2..].trim_start_matches('0'));
    eng.add_spend(&oid, &lab, 0.3, true).unwrap();
    close(state(&eng, &oid, &lab).spent_usd, 0.3);
}

#[test]
fn test_journal_same_text_merges() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.journal(&oid, "trace-ops", "the same finding", "finding").unwrap();
    let entry = eng.journal(&oid, "trace-ops", "the same finding", "finding").unwrap();
    assert_eq!(entry.value["count"], 2);
    assert_eq!(author_entries(&eng, &oid, "journal", "trace-ops").len(), 1);
}

#[test]
fn test_apply_council_each_choice() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "argument": "more money"})).unwrap();
    let st = state(&eng, &oid, "trace-ops");
    assert_eq!((st.cap_usd, st.max_tries), (10.0, 5));

    eng.apply_council(&oid, "trace-ops", &json!({"choice": "another approach", "argument": "a bias-first sizing"})).unwrap();
    let st = state(&eng, &oid, "trace-ops");
    assert_eq!(st.max_tries, 7);
    assert_eq!(st.approach_hint.as_deref(), Some("a bias-first sizing"));

    eng.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "use the table"})).unwrap();
    let st = state(&eng, &oid, "trace-ops");
    assert_eq!(st.max_tries, 9);
    assert_eq!(st.approach_hint.as_deref(), Some("use the table"));
    assert_eq!(council_last(&eng, &oid, "trace-ops")["choice"], "the fallback");

    assert_refused(eng.apply_council(&oid, "trace-ops", &json!({"choice": "guess"})), "");
}

#[test]
fn test_apply_council_reopen_marks_posted_task_stale() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &[]);
    council_decide(&eng, &oid, "trace-ops", "more budget", &["survey-prior"]);
    let st = state(&eng, &oid, "survey-prior");
    assert!(st.stale && st.status == Status::Ready);
}

#[test]
fn test_apply_council_no_quorum_parks_with_the_argument_as_note() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    eng.apply_council(&oid, "trace-ops", &json!({"choice": null, "argument": "Two seats were silent."})).unwrap();
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
    assert_eq!(eng.store.get_order(&oid).unwrap().unwrap().note.as_deref(), Some("Two seats were silent."));
    let st = state(&eng, &oid, "trace-ops");
    assert!(st.lease.is_none() && st.lease_expires.is_none() && st.status == Status::Ready);
    assert_eq!(eng.claim(&oid, "loop-02").unwrap(), None); // a parked order claims nothing
    let rec = council_last(&eng, &oid, "trace-ops");
    assert!(rec["choice"].is_null());
    assert_eq!(rec["argument"], "Two seats were silent.");
    assert!(author_entries(&eng, &oid, "journal", "trace-ops")
        .iter()
        .any(|e| e.value["text"] == "Two seats were silent." && e.value["kind"] == "council"));
    let events: Vec<_> = eng.store.events(&oid, 0, 100_000, false).unwrap().into_iter().filter(|e| e.kind == "council").collect();
    let last = events.last().unwrap();
    assert_eq!(last.task_id.as_deref(), Some("trace-ops"));
    assert_eq!(
        last.message,
        "The council could not reach a quorum on trace-ops. The order is parked until a person resumes it."
    );
}

#[test]
fn test_apply_council_no_quorum_default_note_and_no_lease_needed() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.apply_council(&oid, "trace-ops", &json!({"choice": null})).unwrap();
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
    assert_eq!(eng.store.get_order(&oid).unwrap().unwrap().note.as_deref(), Some("The council could not reach a quorum."));
    assert!(state(&eng, &oid, "trace-ops").lease.is_none());
}

#[test]
fn test_apply_council_no_quorum_still_rejects_unknown_choice() {
    let eng = eng();
    let oid = new_order(&eng);
    assert_refused(eng.apply_council(&oid, "trace-ops", &json!({"choice": "guess"})), "");
    assert_eq!(order_status(&eng, &oid), OrderStatus::Running);
}

#[test]
fn test_apply_council_park_parks_the_order() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "park the order", "argument": "needs a person"})).unwrap();
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
    assert_eq!(eng.claim(&oid, "loop-01").unwrap(), None);
}

#[test]
fn test_foundry_attempts_counts_only_this_orders_foundry_submissions() {
    let eng = eng();
    let oid = new_order(&eng);
    let other = new_order(&eng);
    assert_eq!(eng.foundry_attempts(&oid).unwrap(), 0);
    eng.store.start_attempt(&Attempt::new(&oid, "foundry-accept", 1, 0, "foundry", "/w/1")).unwrap();
    eng.store.start_attempt(&Attempt::new(&oid, "trace-ops", 1, 0, "maker", "/w/2")).unwrap();
    eng.store.start_attempt(&Attempt::new(&other, "foundry-accept", 1, 0, "foundry", "/w/3")).unwrap();
    assert_eq!(eng.foundry_attempts(&oid).unwrap(), 1);
    eng.store.start_attempt(&Attempt::new(&oid, "foundry-accept", 2, 0, "foundry", "/w/4")).unwrap();
    assert_eq!(eng.foundry_attempts(&oid).unwrap(), 2);
    assert_eq!(eng.foundry_attempts(&other).unwrap(), 1);
    assert_eq!(1 + eng.foundry_attempts(&oid).unwrap(), 3); // the submission number for the next attempt
}

#[test]
fn test_open_request_creates_a_lab_task_in_the_requesters_lane() {
    let eng = eng();
    let oid = new_order(&eng);
    let n = eng.task_defs(&oid).unwrap().len();
    let key = eng.open_request(&oid, "set-targets", "block", "Need a bias block",
                               "A bias stage that holds the operating point.", None).unwrap();
    assert_eq!(key, "Q-24");
    let lab = eng.task_def(&oid, "lab-q24").unwrap();
    assert_eq!(lab.kind, "lab");
    assert!(lab.dynamic);
    assert_eq!(lab.lane, eng.task_def(&oid, "set-targets").unwrap().lane);
    assert_eq!(lab.needs, ["sign-access"]);
    assert_eq!(lab.rung.as_deref(), Some("spice"));
    assert_eq!(state(&eng, &oid, "lab-q24").status, Status::Blocked);
    assert!(state(&eng, &oid, "set-targets").extra_uses.iter().any(|u| u == "lab-q24"));
    assert!(eng.graph(&oid).unwrap().uses_of("set-targets").iter().any(|u| u == "lab-q24"));
    assert_eq!(eng.task_defs(&oid).unwrap().len(), n + 1);

    let again = eng.open_request(&oid, "set-targets", "block", "  need a BIAS block ", "other", None).unwrap();
    assert_eq!(again, "Q-24");
    assert_eq!(eng.task_defs(&oid).unwrap().len(), n + 1);

    let own = eng.open_request(&oid, "lab-q24", "answer", "A lab's own question", "detail", None).unwrap();
    assert_eq!(own, "Q-25");
    assert_eq!(eng.task_defs(&oid).unwrap().len(), n + 1);
    assert_eq!(eng.store.latest(&oid, "requests", "Q-25").unwrap().unwrap().value["status"], "noted");
}

#[test]
fn test_sign_refusals_and_the_exact_sentence() {
    let eng = eng();
    let oid = new_order(&eng);
    assert_refused(eng.sign(&oid, "trace-ops", "me", "", None, None), "not a person task");
    assert_refused(eng.sign(&oid, "sign-access", "me", "", None, None), "not waiting");

    drive_until(&eng, &oid, &[], &[]);
    eng.sign(&oid, "sign-access", "Ada", "", None, None).unwrap();
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Done);
    assert!(said(&eng, &oid, "sign-access was signed by a person. The process kits and tool licences arrive."));
    let signature = eng.store.latest(&oid, "orders", "sign-access/signature").unwrap().unwrap();
    assert_eq!(signature.value["signer"], "Ada");
}

#[test]
fn test_sign_refused_while_a_need_is_stale() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    assert_eq!(state(&eng, &oid, "sign-tapeout").status, Status::Person);
    council_decide(&eng, &oid, "sign-tapeout", "more budget", &["predict-lock"]);
    assert_refused(eng.sign(&oid, "sign-tapeout", "Ada", "", None, None),
                   "predict-lock is rerunning. Sign once it posts again.");

    take(&eng, &oid, "predict-lock");
    post_task(&eng, &oid, "predict-lock");
    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    assert!(said(&eng, &oid, "sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked."));
}

/// DESIGN 5.5 T. attn-layout is several steps before the signature: its rerun has not reached the GDSII yet.
#[test]
fn test_nobody_signs_and_nothing_is_sent_while_a_task_far_upstream_is_redone() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    council_decide(&eng, &oid, "floorplan", "more budget", &["attn-layout"]);
    assert_eq!(state(&eng, &oid, "finish-gdsii").status, Status::Done);
    let shown = snap(&eng, &oid);
    assert_eq!(shown["tasks"]["sign-tapeout"]["status"], "blocked");
    assert_eq!(shown["tasks"]["sign-tapeout"]["waits_for"], json!(["attn-layout"]));
    assert!(shown["waiting"].as_array().unwrap().is_empty());
    assert_refused(eng.sign(&oid, "sign-tapeout", "Ada", "", None, None),
                   "attn-layout is rerunning. Sign once it posts again.");
    take(&eng, &oid, "attn-layout");
    post_task(&eng, &oid, "attn-layout"); // the same numbers: nothing moved
    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Ready);
    assert!(eng.holds_still(&oid, "foundry-accept").unwrap());

    council_decide(&eng, &oid, "floorplan", "more budget", &["attn-layout"]);
    assert_eq!(state(&eng, &oid, "sign-tapeout").status, Status::Done, "nothing it covers has moved yet");
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Blocked);
    assert!(!eng.holds_still(&oid, "foundry-accept").unwrap());
    take(&eng, &oid, "attn-layout");
    post_with(&eng, &oid, "attn-layout", "loop-01", json!(2), json!({})); // now it moved: what stands on it goes first
    let waits = snap(&eng, &oid)["tasks"]["foundry-accept"]["waits_for"].clone();
    assert!(waits.as_array().unwrap().iter().any(|w| w == "assemble-chip"));
    work(&eng, &oid, &["foundry-accept"]);
    assert_eq!(state(&eng, &oid, "sign-tapeout").status, Status::Done, "the reruns gave the same files: the signature holds");
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Active);
}

#[test]
fn test_signed_task_needs_signing_again_when_a_need_moves() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Done);
    council_decide(&eng, &oid, "trace-ops", "more budget", &["survey-prior"]);
    take(&eng, &oid, "survey-prior");
    post_with(&eng, &oid, "survey-prior", "loop-01", json!(2), json!({}));
    assert_eq!(state(&eng, &oid, "sign-access").status, Status::Person);
    assert!(said(&eng, &oid, "survey-prior moved. sign-access needs its signature again."));
}

#[test]
fn test_foundry_wait_rejection_and_acceptance() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &["foundry-accept"]);
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Blocked); // sign-tapeout not signed yet

    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Ready);

    council_decide(&eng, &oid, "sign-tapeout", "more budget", &["sign-tapeout"]);
    assert_eq!(state(&eng, &oid, "sign-tapeout").status, Status::Person);
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Blocked);
    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Ready);

    take(&eng, &oid, "foundry-accept");
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    let st = state(&eng, &oid, "foundry-accept");
    assert!(st.lease.as_deref() == Some(FOUNDRY_LEASE) && st.status == Status::Active && st.lease_expires.is_none());
    eng.refresh(&oid).unwrap();
    assert_eq!(state(&eng, &oid, "foundry-accept").lease.as_deref(), Some(FOUNDRY_LEASE));
    let waiting = snap(&eng, &oid)["waiting"].clone();
    let want = json!({"task": "foundry-accept", "kind": "foundry", "label": "Record the foundry's answer"});
    assert!(waiting.as_array().unwrap().contains(&want));

    eng.foundry_result(&oid, "foundry-accept", false, "metal2 spacing fails DRC", None, false).unwrap();
    assert!(state(&eng, &oid, "finish-gdsii").stale);
    assert!(state(&eng, &oid, "sign-tapeout").stale);
    assert_eq!(snap(&eng, &oid)["tasks"]["sign-tapeout"]["waits_for"], json!(["finish-gdsii"]));
    let case = eng.store.latest(&oid, "tests", "finish-gdsii/case/1").unwrap().unwrap();
    assert_eq!(case.value["case"], "metal2 spacing fails DRC");
    assert!(author_entries(&eng, &oid, "journal", "foundry-accept")
        .iter()
        .any(|e| e.value["text"] == "metal2 spacing fails DRC"));
    assert!(said(&eng, &oid, "The foundry rejected the files. finish-gdsii reopens with the foundry's report as a new test."));

    // Fix path: finish-gdsii reruns, sign-tapeout is signed again, the foundry takes the files.
    drive_until(&eng, &oid, &["sign-tapeout"], &["foundry-accept"]);
    assert_eq!(state(&eng, &oid, "sign-tapeout").status, Status::Done);
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Active); // held by loop-01 again
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    eng.foundry_result(&oid, "foundry-accept", true, "accepted", None, false).unwrap();
    assert!(said(&eng, &oid, "The foundry accepted the files."));
    assert_eq!(state(&eng, &oid, "foundry-accept").status, Status::Done);
    assert_eq!(order_status(&eng, &oid), OrderStatus::Finished);
}

#[test]
fn test_whole_order_finishes_with_the_blueprint_sentence() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access", "sign-tapeout"], &[]);
    let shown = snap(&eng, &oid);
    assert_eq!(shown["counts"]["done"], json!(65));
    assert_eq!(eng.blueprint.tasks.len(), 65);
    assert!(shown["tasks"].as_object().unwrap().values().all(|t| t["status"] == "done"));
    assert_eq!(order_status(&eng, &oid), OrderStatus::Finished);
    assert!(factory_core::py::truthy(&shown["finished"]));
    assert!(!factory_core::py::truthy(&shown["running"]));
    let last = eng.store.events(&oid, 0, 100_000, false).unwrap().pop().unwrap();
    assert_eq!(last.kind, "finish");
    let finish = eng.finish_text(&oid).unwrap();
    assert_eq!(last.message, finish);
    assert_eq!(
        finish,
        "Dry run finished: every task of order 1 is done and the simulated foundry accepted its files. \
         No chip was designed: the files are placeholders."
    );
}

// ───────────────────────── repairs after the check ─────────────────────────

#[test]
fn recover_removes_every_hidden_test_even_when_one_is_locked() {
    let eng = eng();
    let oid = new_order(&eng);
    let checker = eng.runs_dir.join(&oid).join("checker");
    for i in 0..30 {
        let hidden = checker.join(format!("t{i}")).join("s").join("tests").join("hidden");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(hidden.join("x.py"), "secret").unwrap();
    }
    let locked = checker.join("t7").join("s").join("tests").join("hidden");
    std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o500)).unwrap();

    eng.recover().unwrap();
    for i in 0..30 {
        assert!(!checker.join(format!("t{i}")).join("s").join("tests").join("hidden").exists(), "t{i} left");
    }
}

#[test]
fn spent_keeps_what_each_addition_loses_so_the_limit_is_reached() {
    let eng = eng_with(Settings { order_cap_usd: 1.0, ..Settings::default() });
    let oid = new_order(&eng);
    let ids: Vec<String> = eng.task_defs(&oid).unwrap().keys().take(10).cloned().collect();
    for tid in &ids {
        eng.add_spend(&oid, tid, 0.1, true).unwrap();
    }
    assert_eq!(eng.spent(&oid).unwrap(), 1.0);
    assert_eq!(eng.claim(&oid, "loop-01").unwrap(), None);
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
}

#[test]
fn resuming_at_the_limit_changes_only_the_order_cap_key() {
    let eng = eng_with(Settings { order_cap_usd: 1.0, ..Settings::default() });
    let oid = new_order(&eng);
    let ids: Vec<String> = eng.task_defs(&oid).unwrap().keys().take(10).cloned().collect();
    for tid in &ids {
        eng.add_spend(&oid, tid, 0.1, true).unwrap();
    }
    assert_eq!(eng.claim(&oid, "loop-01").unwrap(), None);
    // a record as an older factory wrote it: few keys, and no fields of today's settings
    let record = json!({"order_cap_usd": 1.0, "cap_usd": 5.0});
    let change = OrderUpdate { settings: Some(record), ..Default::default() };
    eng.store.update_order(&oid, change).unwrap();

    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    assert_eq!(eng.store.get_order(&oid).unwrap().unwrap().settings, json!({"order_cap_usd": 2.0, "cap_usd": 5.0}));
    assert_eq!(order_status(&eng, &oid), OrderStatus::Running);
}

#[test]
fn an_undone_transaction_leaves_no_graph_in_memory_and_marks_the_order() {
    let eng = eng();
    let oid = new_order(&eng);
    assert!(eng.kept.lock().graphs.contains_key(&oid));
    let note_before = eng.store.get_order(&oid).unwrap().unwrap().note;
    let result: Result<()> = eng.change(&oid, || {
        let note = OrderUpdate { note: Some("undone".into()), ..Default::default() };
        eng.store.update_order(&oid, note)?;
        Err(Error::other("stop"))
    });
    assert!(result.is_err());
    assert!(!eng.kept.lock().graphs.contains_key(&oid));
    assert!(eng.kept.lock().dirty.contains(&oid));
    assert_eq!(eng.store.get_order(&oid).unwrap().unwrap().note, note_before);
}

#[test]
fn raise_stage_cap_uses_the_stage_spend_when_it_is_over_twice_the_cap() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = "trace-ops";
    let stage = eng.task_def(&oid, tid).unwrap().stage;
    let key = format!("stage-cap/{stage}");
    eng.store.put_entry(&oid, "orders", &key, &json!(1.0), Put::by("person")).unwrap();
    eng.add_spend(&oid, tid, 3.0, true).unwrap();
    let spent = eng.stage_money(&oid).unwrap().get(&stage).unwrap().spent;
    assert!(spent > 2.0);

    eng.raise_stage_cap(&oid, tid, 0.5).unwrap();
    let raised = eng.store.latest(&oid, "orders", &key).unwrap().unwrap().value.as_f64().unwrap();
    assert!((raised - (spent + 0.5)).abs() < 1e-9, "raised to {raised}, want {}", spent + 0.5);
}

#[test]
fn the_earlier_of_two_lease_ends_decides_when_the_full_pass_runs() {
    let eng: Engine = eng().eng;
    let oid = new_order(&eng);
    let a = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let b = eng.claim(&oid, "loop-02").unwrap().unwrap();
    let mut early = eng.state(&oid, &a).unwrap();
    early.lease_expires = Some(now() + 0.2);
    eng.store.save_state(&early).unwrap();
    let mut late = eng.state(&oid, &b).unwrap();
    late.lease_expires = Some(now() + 1000.0);
    eng.store.save_state(&late).unwrap();
    eng.mark(&oid);
    eng.refresh(&oid).unwrap();

    std::thread::sleep(Duration::from_millis(400));
    eng.refresh(&oid).unwrap();
    assert!(said(&eng, &oid, &format!("The lease on {a} ran out. Another loop will take it.")));
    assert_eq!(eng.state(&oid, &b).unwrap().lease.as_deref(), Some("loop-02"));
}

#[test]
fn a_retry_time_that_cannot_be_shown_counts_as_none() {
    for bad in [f64::NAN, f64::INFINITY, 1e300] {
        let eng = eng();
        let oid = new_order(&eng);
        let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
        let before = now();
        eng.hold(&oid, &tid, "loop-01", "The service is busy.", Some(bad)).unwrap();
        let until = eng.holding(&oid).unwrap()["until"].as_f64().unwrap();
        assert!(until >= before + 59.0 && until <= now() + 61.0, "{bad}: held until {until}");
        assert_eq!(eng.state(&oid, &tid).unwrap().lease, None);
    }
}
