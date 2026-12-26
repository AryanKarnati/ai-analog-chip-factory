//! The engine's tests of posting, stashing, errors, budgets and foundry results (tests/test_engine.py, lines 634 to 1083).

use crate::stash::{Copied, Stash};
use crate::testkit::*;
use crate::Engine;
use factory_core::contracts::{Attempt, FOUNDRY_LEASE, OrderStatus, Settings, Status, TaskDef};
use factory_core::store::{Find, Put, Store};
use factory_core::Error;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

fn key_set(v: &Value) -> BTreeSet<&str> {
    v.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect()
}

fn total(v: &Value) -> i64 {
    v.as_object().into_iter().flatten().filter_map(|(_, n)| n.as_i64()).sum()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// Every file under a folder, found by walking it.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return found };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn latest_of(eng: &Engine, oid: &str, page: &str, key: &str) -> Option<factory_core::contracts::Entry> {
    eng.store.latest_with_hidden(oid, page, key).unwrap()
}

#[test]
fn test_snapshot_and_order_spec_shapes() {
    let eng = eng();
    let oid = new_order(&eng);
    let snap = eng.snapshot(&oid, 0).unwrap();
    let want = [
        "order", "counts", "tasks", "ready", "leases", "waiting", "events", "last_event", "spent_usd", "p5_ok", "live",
        "order_cap_usd", "hold", "finished", "finish_text", "stages", "running",
    ];
    assert_eq!(key_set(&snap), want.into_iter().collect());
    assert_eq!(total(&snap["counts"]), 65);
    let ready: BTreeSet<&str> = snap["ready"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(ready, FIRST_SEVEN.into_iter().collect());
    let t = &snap["tasks"]["trace-ops"];
    let fields = [
        "status", "step", "tries", "progress", "lease", "stale", "restart", "result_version", "spent_usd", "cap_usd",
        "errors", "councils", "last_outcome", "failed", "dynamic", "note",
    ];
    assert!(fields.iter().all(|f| key_set(t).contains(f)));
    assert!(t["dynamic"] == json!(false) && t["failed"] == json!(false));

    drive_until(&eng, &oid, &["sign-access"], &[]);
    let snap = eng.snapshot(&oid, 0).unwrap();
    assert_eq!(total(&snap["counts"]), 65);
    let kinds: BTreeSet<(String, String)> = snap["waiting"].as_array().unwrap().iter()
        .map(|w| (w["task"].as_str().unwrap().to_string(), w["kind"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(kinds, BTreeSet::from([("sign-tapeout".to_string(), "sign".to_string())]));
    assert_eq!(snap["leases"], json!([]));
    // a page that opens late gets the newest, not the first
    let evs = snap["events"].as_array().unwrap();
    assert!(evs.len() == 200 && evs.last().unwrap()["id"] == snap["last_event"]);
    let ids: Vec<i64> = evs.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
    let last = snap["last_event"].as_i64().unwrap();
    assert_eq!(eng.snapshot(&oid, last).unwrap()["events"], json!([]));

    let spec = eng.order_spec(&oid).unwrap();
    let want = ["stages", "pages", "meta", "tasks"];
    assert!(want.iter().all(|k| key_set(&spec).contains(k)));
    let rows = spec["tasks"].as_array().unwrap();
    assert_eq!(rows.len(), 65);
    let row = rows.iter().find(|r| r["id"] == "sign-tapeout").unwrap();
    assert!(row["state"] == "person" && row["lease"].is_null() && row["progress"].is_null());
    let row = rows.iter().find(|r| r["id"] == "trace-ops").unwrap();
    assert!(row["state"] == "done" && row["lease"].is_null() && row["progress"].is_null());
}

#[test]
fn test_update_settings_persists_and_is_loaded_on_restart() {
    let kit = eng();
    kit.update_settings(&Settings { lease_ttl_s: 42.0, ..Settings::default() }).unwrap();
    let store = Arc::new(Store::open(&kit.dir.path().join("f.sqlite")).unwrap());
    let bp = kit.blueprint.clone();
    let again = Engine::new(store, bp.clone(), &kit.runs_dir, None, Arc::new(FakeTools(bp))).unwrap();
    assert_eq!(again.settings().lease_ttl_s, 42.0);
}

#[test]
fn test_tests_page_names_are_refused_and_the_hidden_entry_is_unchanged() {
    let eng = eng();
    let oid = new_order(&eng);
    let hidden = Put { hidden: true, ..Put::by("factory") };
    eng.store.put_entry(&oid, "tests", "define-evals/hidden", &json!({"sealed": "the cases"}), hidden).unwrap();
    let before = latest_of(&eng, &oid, "tests", "define-evals/hidden").unwrap();
    take(&eng, &oid, "define-evals");
    let nums: Vec<Value> = ["open", "hidden", "x/../y", "summary"]
        .iter()
        .map(|n| json!({"name": n, "value": 1, "page": "tests"}))
        .collect();
    post_with(&eng, &oid, "define-evals", "loop-01", json!(1), json!({"numbers": nums}));
    let after = latest_of(&eng, &oid, "tests", "define-evals/hidden").unwrap();
    assert!(after.version == before.version && after.value == before.value && after.hidden);
    assert!(latest_of(&eng, &oid, "tests", "define-evals/open").is_none());
    let summary = latest_of(&eng, &oid, "tests", "define-evals/summary").unwrap();
    assert!(summary.author == "define-evals" && summary.value != json!(1)); // the engine's, not the number
    assert!(said(&eng, &oid, "define-evals used a number name the factory keeps for itself: open."));
    assert!(said(&eng, &oid, "define-evals used a number name that is not allowed: x/../y."));
}

#[test]
fn test_unnamed_page_goes_to_the_first_written_page() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "define-evals"); // writes only the tests page
    post_with(&eng, &oid, "define-evals", "loop-01", json!(1), json!({"numbers": [{"name": "coverage", "value": 3}]}));
    assert_eq!(latest_of(&eng, &oid, "tests", "define-evals/coverage").unwrap().value, json!(3));
    assert!(latest_of(&eng, &oid, "orders", "define-evals/coverage").is_none());
}

#[test]
fn test_unnamed_page_goes_to_orders_when_the_task_writes_orders() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({"numbers": [{"name": "rate", "value": 7}]}));
    assert_eq!(latest_of(&eng, &oid, "orders", "trace-ops/rate").unwrap().value, json!(7));
}

#[test]
fn test_task_with_no_writes_refuses_its_numbers_with_one_event() {
    let eng = eng();
    let oid = new_order(&eng);
    let d = TaskDef { writes: vec![], ..eng.task_def(&oid, "trace-ops").unwrap() };
    let before = messages(&eng, &oid).len();
    let answer = json!({"numbers": [{"name": "a", "value": 1}, {"name": "b", "value": 2}]});
    let changed = eng.write_answer(&oid, &d, &answer, None, &[], &Stash::default()).unwrap();
    assert!(!changed);
    let after = messages(&eng, &oid);
    assert_eq!(after[before..], ["trace-ops has no page it may write to, so its numbers were refused."]);
    assert!(latest_of(&eng, &oid, "orders", "trace-ops/a").is_none());
}

#[test]
fn test_give_up_three_times_parks_the_order_with_the_note() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    eng.give_up(&oid, &tid, "loop-01", "the agent crashed").unwrap();
    let st = eng.state(&oid, &tid).unwrap();
    assert!(st.errors == 1 && st.lease.is_none() && st.status == Status::Ready);
    assert_eq!(order_status(&eng, &oid), OrderStatus::Running);
    for _ in 0..2 {
        assert_eq!(eng.claim(&oid, "loop-01").unwrap(), Some(tid.clone()));
        eng.give_up(&oid, &tid, "loop-01", "the agent crashed").unwrap();
    }
    assert_eq!(eng.state(&oid, &tid).unwrap().errors, 3);
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
    let note = format!(
        "{tid} hit the same error 3 times: the agent crashed. The order is parked until a person resumes it."
    );
    assert_eq!(eng.store.get_order(&oid).unwrap().unwrap().note.as_deref(), Some(note.as_str()));
    assert!(said(&eng, &oid, &note));
    assert_eq!(eng.claim(&oid, "loop-02").unwrap(), None);
}

#[test]
fn test_give_up_without_the_lease_does_not_raise() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.give_up(&oid, "trace-ops", "loop-99", "not my task").unwrap();
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().errors, 1);
    assert!(said(&eng, &oid, "trace-ops stopped on an error: not my task"));
}

#[test]
fn test_errors_reset_on_a_post_but_not_on_a_failed_try() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    eng.give_up(&oid, &tid, "loop-01", "x").unwrap();
    assert_eq!(eng.state(&oid, &tid).unwrap().errors, 1);
    take(&eng, &oid, &tid);
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "a case", None, "case").unwrap(), "retry");
    assert_eq!(eng.state(&oid, &tid).unwrap().errors, 1);
    eng.release(&oid, &tid, "loop-01", "").unwrap();
    eng.give_up(&oid, &tid, "loop-01", "y").unwrap();
    take(&eng, &oid, &tid);
    post_task(&eng, &oid, &tid);
    assert_eq!(eng.state(&oid, &tid).unwrap().errors, 0);
}

#[test]
fn test_stale_rerun_starts_with_zero_spend_and_the_total_keeps_the_sum() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &[]);
    eng.add_spend(&oid, "trace-ops", 0.4, true).unwrap();
    assert!(near(eng.state(&oid, "trace-ops").unwrap().spent_usd, 0.4));
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "reopen": ["trace-ops"]})).unwrap();
    take(&eng, &oid, "trace-ops");
    let st = eng.state(&oid, "trace-ops").unwrap();
    assert_eq!(st.spent_usd, 0.0);
    assert!(near(st.spent_total_usd, 0.4));
    eng.add_spend(&oid, "trace-ops", 0.1, true).unwrap();
    let st = eng.state(&oid, "trace-ops").unwrap();
    assert!(near(st.spent_usd, 0.1));
    assert!(near(st.spent_total_usd, 0.5));
    assert!(near(eng.spent(&oid).unwrap(), 0.5));
    let shown = eng.snapshot(&oid, 0).unwrap()["tasks"]["trace-ops"]["spent_total_usd"].as_f64().unwrap();
    assert!(near(shown, 0.5));
}

#[test]
fn test_recover_releases_loop_leases_and_keeps_the_foundry_lease() {
    let eng = eng();
    let oid = new_order(&eng);
    let a = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let b = eng.claim(&oid, "loop-02").unwrap().unwrap();
    let c = eng.claim(&oid, "loop-03").unwrap().unwrap();
    let mut st = eng.state(&oid, &c).unwrap();
    st.lease = Some(FOUNDRY_LEASE.into());
    st.lease_expires = None;
    eng.store.save_state(&st).unwrap();
    assert_eq!(eng.recover().unwrap(), 2);
    for tid in [&a, &b] {
        let s = eng.state(&oid, tid).unwrap();
        assert!(s.lease.is_none() && s.status == Status::Ready);
        assert!(said(&eng, &oid, &format!("The factory restarted. {tid} goes back to the ready list.")));
    }
    assert_eq!(eng.state(&oid, &c).unwrap().lease.as_deref(), Some(FOUNDRY_LEASE));
    assert_eq!(eng.recover().unwrap(), 0);
}

#[test]
fn test_recover_deletes_the_hidden_tests_a_crash_left_behind() {
    let eng = eng();
    let oid = new_order(&eng);
    let checker = eng.runs_dir.join(&oid).join("checker");
    for rel in [
        "run/factory-hidden-1/test_a.py",
        "trace-ops/try-1-ab/tests/hidden/test_a.py",
        "trace-ops/try-1-ab/sealed/items.json",
        "trace-ops/try-1-ab/tests/open/test_b.py",
    ] {
        let path = checker.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "x").unwrap();
    }
    eng.recover().unwrap();
    let left: Vec<String> = files_under(&checker)
        .iter()
        .map(|p| p.strip_prefix(&checker).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(left, ["trace-ops/try-1-ab/tests/open/test_b.py"]);
}

#[test]
fn test_resigning_the_same_covers_does_not_make_dependents_stale() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &[]);
    let dependents: Vec<String> = eng.graph(&oid).unwrap().dependents("sign-access")
        .into_iter()
        .filter(|t| eng.state(&oid, t).unwrap().result_version >= 1)
        .collect();
    assert!(!dependents.is_empty());
    let before: Vec<i64> = dependents.iter().map(|t| eng.state(&oid, t).unwrap().result_version).collect();

    eng.apply_council(&oid, "sign-access", &json!({"choice": "more budget", "reopen": ["sign-access"]})).unwrap();
    let sig_v = latest_of(&eng, &oid, "orders", "sign-access/signature").unwrap().version;
    let signed_v = eng.state(&oid, "sign-access").unwrap().result_version;
    eng.sign(&oid, "sign-access", "tester", "", None, None).unwrap();
    assert_eq!(latest_of(&eng, &oid, "orders", "sign-access/signature").unwrap().version, sig_v + 1); // still stored
    let st = eng.state(&oid, "sign-access").unwrap();
    assert_eq!(st.result_version, signed_v); // nothing new covered
    assert_eq!(st.status, Status::Done);
    for (t, v) in dependents.iter().zip(&before) {
        let st = eng.state(&oid, t).unwrap();
        assert!(!st.stale);
        assert_eq!(st.result_version, *v);
    }

    // a different signer is a different signature: dependents are reached
    eng.apply_council(&oid, "sign-access", &json!({"choice": "more budget", "reopen": ["sign-access"]})).unwrap();
    eng.sign(&oid, "sign-access", "someone else", "", None, None).unwrap();
    assert!(dependents.iter().all(|t| eng.state(&oid, t).unwrap().stale));
}

#[test]
fn test_a_bad_reopen_id_is_journaled_and_does_not_raise() {
    let eng = eng();
    let oid = new_order(&eng);
    work(&eng, &oid, &[]);
    let decision = json!({"choice": "more budget", "reopen": ["no-such-task", "survey-prior"]});
    eng.apply_council(&oid, "trace-ops", &decision).unwrap();
    assert!(eng.state(&oid, "survey-prior").unwrap().stale);
    let rec = eng.store.council(&oid, Some("trace-ops")).unwrap().pop().unwrap();
    assert_eq!(rec["reopen"], json!(["survey-prior"]));
    let journal = Find { author: Some("trace-ops"), ..Find::default() };
    let text = "The council asked to reopen no-such-task, which is not a task of this order.";
    assert!(eng.store.entries(&oid, "journal", journal).unwrap().iter()
        .any(|e| e.value["text"] == text && e.value["kind"] == "finding"));
}

#[test]
fn test_approach_hint_is_set_for_another_approach_and_cleared_by_a_post() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "another approach", "argument": "bias first"})).unwrap();
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().approach_hint.as_deref(), Some("bias first"));
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "argument": "more money"})).unwrap();
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().approach_hint.as_deref(), Some("bias first"));
    take(&eng, &oid, "trace-ops");
    post_task(&eng, &oid, "trace-ops");
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().approach_hint, None);
}

#[test]
fn test_foundry_result_closes_the_running_foundry_attempt() {
    let eng = eng();
    let oid = new_order(&eng);
    drive_until(&eng, &oid, &["sign-access"], &["foundry-accept"]);
    eng.sign(&oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    take(&eng, &oid, "foundry-accept");
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    let a1 = eng.store.start_attempt(&Attempt::new(&oid, "foundry-accept", 1, 0, "foundry", "/w/f1")).unwrap();
    eng.foundry_result(&oid, "foundry-accept", false, "metal2 spacing fails DRC\nsecond line", None, false).unwrap();
    let att = eng.store.get_attempt(a1).unwrap().unwrap();
    assert!(att.outcome == "fail" && att.summary == "metal2 spacing fails DRC" && att.ended_at.is_some());

    drive_until(&eng, &oid, &["sign-tapeout"], &["foundry-accept"]);
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    let a2 = eng.store.start_attempt(&Attempt::new(&oid, "foundry-accept", 2, 0, "foundry", "/w/f2")).unwrap();
    eng.foundry_result(&oid, "foundry-accept", true, "accepted", None, false).unwrap();
    let att = eng.store.get_attempt(a2).unwrap().unwrap();
    assert!(att.outcome == "pass" && att.summary == "accepted");
    assert_eq!(eng.store.get_attempt(a1).unwrap().unwrap().outcome, "fail");
}

#[test]
fn test_fail_try_finding_writes_no_case_entry_but_counts_the_try() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "no runnable test", None, "finding").unwrap(), "retry");
    let prefix = format!("{tid}/case/");
    let cases = Find { prefix: Some(&prefix), include_hidden: true, ..Find::default() };
    assert!(eng.store.entries(&oid, "tests", cases).unwrap().is_empty());
    let st = eng.state(&oid, &tid).unwrap();
    assert!(st.tries == 2 && st.last_outcome.as_deref() == Some("fail"));
    let journal = Find { author: Some(&tid), ..Find::default() };
    assert!(eng.store.entries(&oid, "journal", journal).unwrap().iter()
        .any(|e| e.value["text"] == "no runnable test" && e.value["kind"] == "finding"));
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "again", None, "finding").unwrap(), "retry");
    assert_eq!(eng.fail_try(&oid, &tid, "loop-01", "again", None, "finding").unwrap(), "council");
    let err = eng.fail_try(&oid, &tid, "loop-01", "x", None, "guess").unwrap_err();
    assert!(matches!(err, Error::Invalid(_)));
}

#[test]
fn test_journal_key_includes_the_kind() {
    let eng = eng();
    let oid = new_order(&eng);
    let a = eng.journal(&oid, "trace-ops", "same text", "finding").unwrap();
    let b = eng.journal(&oid, "trace-ops", "same text", "case").unwrap();
    assert_ne!(a.key, b.key);
    assert_eq!(eng.journal(&oid, "trace-ops", "same text", "case").unwrap().value["count"], json!(2));
}

#[test]
fn test_artifacts_are_copied_before_the_engine_lock_is_taken() {
    let kit = eng();
    let oid = new_order(&kit);
    work(&kit, &oid, &[]);
    let approach = kit.dir.path().join("approach");
    std::fs::create_dir_all(&approach).unwrap();
    std::fs::write(approach.join("out.txt"), "hello").unwrap();
    kit.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "reopen": ["trace-ops"]})).unwrap();
    take(&kit, &oid, "trace-ops");
    // Everything the stash needs is read before the lock is taken here.
    let d = kit.task_def(&oid, "trace-ops").unwrap();
    let answer = answer(&kit, &oid, "trace-ops", json!(1), json!({"artifacts": ["out.txt"]}));
    let used = kit.state(&oid, "trace-ops").unwrap().claim_inputs;
    // This thread holds the engine's lock. A stash that waited for it would never answer.
    let guard = kit.store.lock();
    let (tx, rx) = mpsc::channel();
    let got = std::thread::scope(|s| {
        s.spawn(|| {
            let _ = tx.send(kit.stash_answer(&oid, &d, &answer, Some(&approach)));
        });
        let got = rx.recv_timeout(Duration::from_secs(10));
        drop(guard);
        got
    });
    let stash = got.expect("the stash waited for the engine's lock").unwrap();
    assert!(matches!(stash.artifacts.get("out.txt"), Some(Copied::File(_))));
    kit.post(&oid, "trace-ops", "loop-01", None, &answer, &used, Some(&approach), false).unwrap();
    assert!(latest_of(&kit, &oid, "orders", "trace-ops/artifacts").is_some());
}

#[test]
fn test_post_checks_the_lease_again_under_the_lock() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let mut st = eng.state(&oid, &tid).unwrap();
    st.lease = Some("loop-02".into());
    eng.store.save_state(&st).unwrap();
    let answer = answer(&eng, &oid, &tid, json!(1), json!({}));
    let err = eng.post(&oid, &tid, "loop-01", None, &answer, &IndexMap::new(), None, false).unwrap_err();
    assert!(matches!(err, Error::LeaseLost(_)));
    assert!(latest_of(&eng, &oid, "orders", &format!("{tid}/summary")).is_none());
}

#[test]
fn test_refresh_is_cheap_when_nothing_changed() {
    // The Python test counted calls to _states. Here a state that a full pass would fix is written behind the
    // engine's back: a refresh that changed nothing leaves it alone, a full refresh corrects it.
    let eng = eng();
    let oid = new_order(&eng);
    eng.refresh(&oid).unwrap();
    let graph = eng.graph(&oid).unwrap();
    let blocked = graph.tasks.keys()
        .find(|t| eng.state(&oid, t.as_str()).unwrap().status == Status::Blocked)
        .cloned()
        .unwrap();
    let mut st = eng.state(&oid, &blocked).unwrap();
    st.status = Status::Ready;
    eng.store.save_state(&st).unwrap();
    eng.refresh(&oid).unwrap();
    assert_eq!(eng.state(&oid, &blocked).unwrap().status, Status::Ready);
    eng.refresh_all(&oid).unwrap();
    assert_eq!(eng.state(&oid, &blocked).unwrap().status, Status::Blocked);
}

#[test]
fn test_plain_refresh_still_expires_a_lease_when_its_time_is_up() {
    let eng = eng();
    eng.update_settings(&Settings { lease_ttl_s: 0.05, ..Settings::default() }).unwrap();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    eng.refresh(&oid).unwrap();
    assert_eq!(eng.state(&oid, &tid).unwrap().status, Status::Ready);
    assert!(said(&eng, &oid, &format!("The lease on {tid} ran out. Another loop will take it.")));
}

#[test]
fn test_council_spend_counts_to_the_total_but_not_the_run_cap() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    eng.add_spend(&oid, "trace-ops", 0.5, true).unwrap();
    eng.add_spend(&oid, "trace-ops", 4.0, false).unwrap();
    let st = eng.state(&oid, "trace-ops").unwrap();
    assert!(near(st.spent_usd, 0.5) && near(st.spent_total_usd, 4.5));
    assert!(near(eng.spent(&oid).unwrap(), 4.5));
}

#[test]
fn test_council_count_resets_when_a_person_resumes_a_parked_order() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "x", "reopen": []})).unwrap();
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().councils, 1);
    eng.set_order_status(&oid, OrderStatus::Parked, "Parked by the test.").unwrap();
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    assert_eq!(eng.state(&oid, "trace-ops").unwrap().councils, 0);
}

#[test]
fn test_fail_try_then_give_up_three_times_parks_the_order() {
    let eng = eng();
    let oid = new_order(&eng);
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    for i in 0..3 {
        if i > 0 {
            assert_eq!(eng.claim(&oid, "loop-01").unwrap(), Some(tid.clone()));
        }
        eng.fail_try(&oid, &tid, "loop-01", &format!("case {i}"), None, "case").unwrap();
        eng.give_up(&oid, &tid, "loop-01", "the agent crashed").unwrap();
    }
    assert_eq!(eng.state(&oid, &tid).unwrap().errors, 3);
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
}

#[test]
fn test_resume_after_a_park_clears_errors_and_councils() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "x", "reopen": []})).unwrap();
    eng.give_up(&oid, "trace-ops", "loop-01", "boom").unwrap();
    for _ in 0..2 {
        assert_eq!(eng.claim(&oid, "loop-01").unwrap().as_deref(), Some("trace-ops"));
        eng.give_up(&oid, "trace-ops", "loop-01", "boom").unwrap();
    }
    assert_eq!(order_status(&eng, &oid), OrderStatus::Parked);
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let st = eng.state(&oid, "trace-ops").unwrap();
    assert!(st.errors == 0 && st.councils == 0);
}

#[test]
fn test_more_budget_doubles_the_run_cap_and_a_new_run_restores_the_settings() {
    let eng = eng();
    let oid = new_order(&eng);
    let base = eng.order_settings(&oid).unwrap();
    let tid = eng.claim(&oid, "loop-01").unwrap().unwrap();
    eng.apply_council(&oid, &tid, &json!({"choice": "more budget", "reopen": []})).unwrap();
    let st = eng.state(&oid, &tid).unwrap();
    assert!(near(st.cap_usd, base.cap_usd * 2.0));
    assert_eq!(st.max_tries, base.max_tries + 2);
    post_task(&eng, &oid, &tid);
    eng.apply_council(&oid, &tid, &json!({"choice": "park the order", "argument": "", "reopen": [tid.clone()]})).unwrap();
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    take(&eng, &oid, &tid);
    let st = eng.state(&oid, &tid).unwrap();
    assert!(near(st.cap_usd, base.cap_usd));
    assert_eq!(st.max_tries, base.max_tries);
    assert_eq!(st.spent_usd, 0.0);
}

#[test]
fn test_stash_leaves_no_tmp_files_and_concurrent_stashes_make_one_complete_file() {
    let kit = eng();
    let oid = new_order(&kit);
    let src = kit.dir.path().join("data.bin");
    std::fs::write(&src, vec![b'x'; 200_000]).unwrap();
    let barrier = std::sync::Barrier::new(8);
    let results: Vec<factory_core::Result<(String, String, u64)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    barrier.wait();
                    kit.stash(&oid, "trace-ops", &src)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let made: Vec<(String, String, u64)> = results.into_iter().collect::<factory_core::Result<_>>().unwrap();
    assert_eq!(made.len(), 8);
    assert!(made.windows(2).all(|w| w[0] == w[1]));
    let (rel, _, size) = &made[0];
    assert_eq!(*size, 200_000);
    let dest = kit.runs_dir.join(&oid).join(rel);
    assert_eq!(std::fs::read(&dest).unwrap(), std::fs::read(&src).unwrap());
    assert!(files_under(&kit.runs_dir).iter().all(|p| !p.file_name().unwrap().to_string_lossy().contains(".tmp-")));
    let names: Vec<String> = std::fs::read_dir(dest.parent().unwrap()).unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [dest.file_name().unwrap().to_string_lossy().into_owned()]);
}

// Not ported: test_fallback_registry_gets_the_engines_runs_dir. The Python engine builds its own ToolRegistry when it is
// not handed one. In Rust the caller always hands the registry to Engine::new, so there is no fallback to test.

/// A make of `task` that ended with something to judge and cost `usd`, booked on the task.
fn made(eng: &Engine, oid: &str, task: &str, n: i64, usd: f64) {
    let id = eng.store.start_attempt(&Attempt::new(oid, task, n, 0, "maker", format!("/w/{n}"))).unwrap();
    eng.store.finish_attempt(id, "fail", usd, "it broke").unwrap();
    eng.add_spend(oid, task, usd, true).unwrap();
}

#[test]
fn a_try_that_the_rest_of_the_money_cannot_pay_for_goes_to_the_council() {
    let eng = eng();
    let oid = new_order(&eng);
    let task = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let mut st = eng.state(&oid, &task).unwrap();
    (st.cap_usd, st.max_tries) = (5.0, 10);
    eng.store.save_state(&st).unwrap();
    assert_eq!(eng.make_cost(&oid, &task).unwrap(), 0.0);
    made(&eng, &oid, &task, 1, 2.2);
    assert_eq!(eng.fail_try(&oid, &task, "loop-01", "it broke", None, "finding").unwrap(), "retry");       // 2.80 are left
    made(&eng, &oid, &task, 2, 1.0);
    assert_eq!(eng.fail_try(&oid, &task, "loop-01", "it broke", None, "finding").unwrap(), "retry");       // 1.80, a make: 1.60
    made(&eng, &oid, &task, 3, 1.3);
    assert_eq!(eng.fail_try(&oid, &task, "loop-01", "it broke", None, "finding").unwrap(), "council");     // 0.50, half a make: 0.75
    // each choice that promises two more tries also gives the money for them
    eng.apply_council(&oid, &task, &json!({"choice": "another approach", "argument": "do it another way"})).unwrap();
    let st = eng.state(&oid, &task).unwrap();
    assert!(near(st.cap_usd - st.spent_usd, 4.5), "two checked makes of 1.50 each: {}", st.cap_usd - st.spent_usd);
    assert!(!eng.used_up(&oid, &st).unwrap());
    // and money that is there already is left alone
    eng.apply_council(&oid, &task, &json!({"choice": "the fallback", "argument": "the plain way"})).unwrap();
    assert!(near(eng.state(&oid, &task).unwrap().cap_usd, st.cap_usd));
}

#[test]
fn a_maker_that_asked_the_council_gets_the_money_to_make_the_work_again() {
    // clear-rights asked with 0.35 left of 10. The test was written again, and the make died with nothing left (F26)
    let eng = eng();
    let oid = new_order(&eng);
    let task = eng.claim(&oid, "loop-01").unwrap().unwrap();
    let mut st = eng.state(&oid, &task).unwrap();
    st.cap_usd = 5.0;
    eng.store.save_state(&st).unwrap();
    made(&eng, &oid, &task, 1, 4.0);
    let left = |eng: &Engine| {
        let st = eng.state(&oid, &task).unwrap();
        st.cap_usd - st.spent_usd
    };
    assert!(near(left(&eng), 1.0));
    eng.pay_for_decision(&oid, &task, 2.0).unwrap();
    assert!(near(left(&eng), 6.0), "one checked make at 4.00, the dearer of the two: {}", left(&eng));
    // money that is there already is left alone
    eng.pay_for_decision(&oid, &task, 2.0).unwrap();
    assert!(near(left(&eng), 6.0));
}
