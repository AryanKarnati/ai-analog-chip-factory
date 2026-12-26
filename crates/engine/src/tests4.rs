//! Tests for requests, the journal, signatures, the foundry, the snapshot and the order's settings (DESIGN §4.8 to §4.11).
//! Ported from tests/test_engine.py, the tests of round 7 to round 9.

use crate::Engine;
use crate::StageMoney;
use crate::testkit::*;
use factory_core::contracts::{Attempt, OrderStatus, PAGES, Settings, Status};
use factory_core::store::{Find, OrderUpdate, Put};
use factory_core::py;
use indexmap::IndexMap;
use serde_json::{Value, json};

/// Settings of a live order with the given foundry (the Python LIVE_MANUAL, with its foundry changed).
fn live(foundry: &str) -> Settings {
    Settings::from_value(&json!({"maker": {"type": "claude-code", "model": "opus", "family": "anthropic"},
                                 "foundry": foundry}))
}

/// The error text of a refused call must contain `text` (Python's `pytest.raises(..., match=...)`).
fn refused<T: std::fmt::Debug>(result: factory_core::Result<T>, text: &str) {
    let err = result.expect_err("the call should have been refused");
    assert!(err.to_string().contains(text), "{err} does not say {text}");
}

fn latest_value(kit: &Engine, oid: &str, page: &str, key: &str) -> Value {
    kit.store.latest(oid, page, key).unwrap().unwrap().value
}

fn put(kit: &Engine, oid: &str, page: &str, key: &str, value: Value, author: &str) {
    kit.store.put_entry(oid, page, key, &value, Put::by(author)).unwrap();
}

/// The keys of a page, in the order the store lists them.
fn keys_of(kit: &Engine, oid: &str, page: &str) -> Vec<String> {
    kit.store.entries(oid, page, Find::default()).unwrap().into_iter().map(|e| e.key).collect()
}

fn form_of(kit: &Engine, oid: &str) -> Value {
    latest_value(kit, oid, "orders", "order/form")
}

fn stage_of(kit: &Engine, oid: &str, tid: &str) -> String {
    kit.task_def(oid, tid).unwrap().stage
}

fn status_of(kit: &Engine, oid: &str, tid: &str) -> Status {
    kit.state(oid, tid).unwrap().status
}

/// The loop holds tid: take it, unless an earlier take already put it on this loop's lease.
fn lease(kit: &Engine, oid: &str, tid: &str, loop_id: &str) {
    if kit.state(oid, tid).unwrap().lease.as_deref() != Some(loop_id) {
        take_as(kit, oid, tid, loop_id);
    }
}

/// Claim and post until tid is posted. Other tasks claimed on the way are posted too.
fn claim_post(kit: &Engine, oid: &str, tid: &str) {
    for _ in 0..500 {
        let got = kit.claim(oid, "loop-01").unwrap().expect("nothing is ready");
        if got == tid {
            post_task(kit, oid, tid);
            return;
        }
        post_task(kit, oid, &got);
    }
    panic!("claim_post did not settle");
}

/// The newest visible entry under this key on any page (a checked estimate may sit on any page).
fn find_latest(kit: &Engine, oid: &str, key: &str) -> Option<factory_core::contracts::Entry> {
    PAGES.iter().find_map(|page| kit.store.latest(oid, page, key).unwrap())
}

/// A block of the library, made by trace-ops in `oid`.
fn library_block(kit: &Engine, oid: &str, name: &str, description: &str) {
    let file = format!("{name}.py");
    let data = format!("print('{name}')\n");
    let (rel, sha, n) = kit.stash_bytes(oid, "blocks", &file, data.as_bytes()).unwrap();
    let block = json!({"description": description, "task": "trace-ops",
                       "files": [{"name": file, "path": rel, "sha256": sha, "bytes": n}]});
    put(kit, oid, "library", name, block, "trace-ops");
}

/// trace-ops posts its estimate x, with the band it assumed (DESIGN 5.5 band).
fn post_estimate(kit: &Engine, oid: &str, value: i64, unit: Option<&str>, band: Option<(i64, i64)>) {
    lease(kit, oid, "trace-ops", "loop-01");
    let mut number = json!({"name": "x", "value": value, "rung": "guess", "unit": unit});
    if let Some((low, high)) = band {
        number["band"] = json!([low, high]);
    }
    let ans = json!({"summary": "s", "numbers": [number], "artifacts": [], "library": [], "requests": [], "tools": [],
                     "journal": [], "decision_needed": null});
    let used = kit.state(oid, "trace-ops").unwrap().claim_inputs;
    kit.post(oid, "trace-ops", "loop-01", None, &ans, &used, None, false).unwrap();
}

/// define-evals measures x again at the model rung and names the estimate it checks (trace-ops/x).
fn measure(kit: &Engine, oid: &str, value: i64, unit: &str) {
    lease(kit, oid, "define-evals", "loop-01");
    let number = json!({"name": "x", "value": value, "rung": "model", "unit": unit, "checks": "trace-ops/x"});
    let ans = json!({"summary": "s", "numbers": [number], "artifacts": [], "library": [], "requests": [], "tools": [],
                     "journal": [], "decision_needed": null});
    let used = kit.state(oid, "define-evals").unwrap().claim_inputs;
    kit.post(oid, "define-evals", "loop-01", None, &ans, &used, None, false).unwrap();
}

/// Manual foundry, with the foundry step waiting for the files.
fn manual_foundry_at_gate(kit: &Engine, oid: &str) {
    kit.update_order_settings(oid, &live("manual")).unwrap();
    drive_until(kit, oid, &["sign-access"], &["foundry-accept"]);
    kit.sign(oid, "sign-tapeout", "Ada", "", None, None).unwrap();
    take(kit, oid, "foundry-accept");
    kit.foundry_wait(oid, "foundry-accept", "loop-01").unwrap();
}

/// The first line of a text that comes after `marker` (the cut-off note of a long value).
fn after(text: &str, marker: &str) -> String {
    text.split(marker).nth(1).unwrap_or("").to_string()
}

#[test]
fn test_finish_text_says_what_the_finish_proves_by_foundry_kind() {
    let kit = eng();
    let oid = new_order(&kit);
    assert!(kit.finish_text(&oid).unwrap().starts_with("Dry run finished: every task of order 1 is done"));
    kit.update_order_settings(&oid, &live("dryrun")).unwrap();
    assert_eq!(kit.finish_text(&oid).unwrap(),
               "Every task of order 1 is done. The foundry was simulated, so nobody has checked or accepted these files yet.");
    kit.update_order_settings(&oid, &live("local-precheck")).unwrap();
    assert_eq!(kit.finish_text(&oid).unwrap(),
               "Every task of order 1 is done. The precheck on this computer passed the signed files, but no foundry has \
                seen them yet.");
    let second = new_order(&kit);
    kit.update_order_settings(&second, &live("manual")).unwrap();
    let sentence = py::str_of(&kit.blueprint.raw["meta"]["finished"]).replace("order 1", "order 2");
    assert_eq!(kit.finish_text(&second).unwrap(), sentence);
    assert!(kit.snapshot(&second, 0).unwrap()["finish_text"].is_null());
}

#[test]
fn test_change_order_writes_one_event_and_tests_every_result_again() {
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    post_task(&kit, &oid, "trace-ops");
    lease(&kit, &oid, "run-reference", "loop-01"); // at work when the order changes
    let mut form = form_of(&kit, &oid);
    form["budget_usd"] = json!(5000);
    form["targets"] = json!({"tokens_per_s": 10000});
    let changed = kit.change_order(&oid, &form).unwrap();
    assert_eq!(changed, ["budget_usd", "targets.tokens_per_s"]);
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
    assert!(kit.state(&oid, "run-reference").unwrap().restart);
    assert!(!kit.state(&oid, "sign-access").unwrap().stale);
    assert_eq!(messages(&kit, &oid).last().unwrap(),
               "A person changed the order: budget_usd none → 5000, targets.tokens_per_s none → 10000. Every result is \
                tested again on it.");
    let latest = kit.store.latest(&oid, "orders", "order/form").unwrap().unwrap();
    assert_eq!(latest.version, 2);
    assert_eq!(latest.author, "person");
    assert_eq!(latest.value["targets"], json!({"tokens_per_s": 10000}));
    let context = kit.rerun_context(&oid, "trace-ops").unwrap().unwrap();
    let moved = context["moved"].as_array().unwrap().iter().find(|m| m["key"] == "order/form").unwrap();
    assert_eq!(moved["old"], json!({"budget_usd": null, "targets.tokens_per_s": null}));
    assert_eq!(moved["new"], json!({"budget_usd": 5000, "targets.tokens_per_s": 10000}));
}

#[test]
fn test_a_changed_order_sends_back_the_tasks_whose_card_says_so() {
    // a target of 99% also passes an order that asks for 95%: testing the old result again would keep it (F21)
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let mut form = form_of(&kit, &oid);
    form["notes"] = json!("only a remark");
    kit.change_order(&oid, &form).unwrap();
    let reopened = |kit: &Engine| -> Vec<String> {
        kit.store.list_states(&oid).unwrap().into_iter().filter(|s| !s.reopened.is_empty()).map(|s| s.task_id).collect()
    };
    assert!(reopened(&kit).is_empty());
    form["targets"]["accuracy_floor"] = json!(0.95);
    kit.change_order(&oid, &form).unwrap();
    let mut got = reopened(&kit);
    got.sort();
    assert_eq!(got, ["define-evals", "set-targets", "trace-ops"]);
    let why = kit.rerun_context(&oid, "set-targets").unwrap().unwrap()["reopened"][0].clone();
    assert_eq!(why["by"], "person");
    assert!(why["question"].as_str().unwrap().contains("targets.accuracy_floor none → 0.95"), "{why}");
    assert!(kit.state(&oid, "physics-budget").unwrap().stale, "the others are tested again");
}

#[test]
fn test_the_owner_sends_a_finished_task_back_with_a_reason() {
    let kit = eng();
    let oid = new_order(&kit);
    refused(kit.send_back(&oid, "trace-ops", "too rough"), "trace-ops has no result yet that could be sent back.");
    take(&kit, &oid, "trace-ops");
    post_task(&kit, &oid, "trace-ops");
    refused(kit.send_back(&oid, "trace-ops", "  "), "Say why the task has to be done again.");
    refused(kit.send_back(&oid, "sign-access", "no"), "sign-access has no result yet that could be sent back.");
    kit.send_back(&oid, "trace-ops", " too rough ").unwrap();
    let st = kit.state(&oid, "trace-ops").unwrap();
    assert!(st.stale && st.status == Status::Ready);
    assert_eq!(st.reopened[0]["question"], "too rough");
    assert_eq!(messages(&kit, &oid).last().unwrap(), "A person sent trace-ops back: too rough");
    take(&kit, &oid, "trace-ops");
    post_task(&kit, &oid, "trace-ops");
    let st = kit.state(&oid, "trace-ops").unwrap();
    assert!(!st.stale && st.reopened.is_empty(), "the new result answers it");
}

#[test]
fn test_a_rerun_lets_the_tasks_it_reads_from_go_first() {
    // set-targets only uses physics-budget, and that one only uses device-data: neither waits by itself
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let mut form = kit.store.get_order(&oid).unwrap().unwrap().form;
    form["targets"]["accuracy_floor"] = json!(0.95);
    kit.change_order(&oid, &form).unwrap();
    let mut order = Vec::new();
    while let Some(tid) = kit.claim(&oid, "loop-01").unwrap() {
        post_with(&kit, &oid, &tid, "loop-01", json!(2), json!({}));
        order.push(tid);
        assert!(order.len() < 200, "it does not settle: {order:?}");
    }
    let runs = |t: &str| order.iter().enumerate().filter(|(_, x)| *x == t).map(|(i, _)| i).collect::<Vec<_>>();
    let (device, budget, targets) = (runs("device-data"), runs("physics-budget"), runs("set-targets"));
    assert!(device[0] < budget[0] && budget[0] < targets[0], "{device:?} {budget:?} {targets:?}");
    assert_eq!((device.len(), budget.len(), targets.len()), (1, 1, 1), "none of them runs twice: {order:?}");
}

#[test]
fn test_a_first_run_waits_for_a_needed_task_that_is_being_done_again_while_there_is_other_work() {
    // the second agent worked on tasks that stand on a budget which was just being made again (F24)
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &["pick-process", "plan-current"]);
    for tid in ["pick-process", "plan-current"] {
        if kit.state(&oid, tid).unwrap().status == Status::Active {
            kit.release(&oid, tid, "loop-01", "").unwrap();
        }
    }
    kit.send_back(&oid, "physics-budget", "faster").unwrap();
    assert_eq!(kit.claim(&oid, "loop-01").unwrap().as_deref(), Some("physics-budget"));
    let mut order = Vec::new();
    while let Some(tid) = kit.claim(&oid, "loop-02").unwrap() {
        order.push(tid);
    }
    assert_eq!(order.last().map(String::as_str), Some("pick-process"), "all other work comes first: {order:?}");
    assert!(order.len() > 1, "{order:?}");
}

#[test]
fn test_a_rerun_whose_input_is_being_worked_on_waits_while_there_is_other_work() {
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let mut form = kit.store.get_order(&oid).unwrap().unwrap().form;
    form["targets"]["accuracy_floor"] = json!(0.95);
    kit.change_order(&oid, &form).unwrap();
    let mut order = Vec::new();
    while let Some(tid) = kit.claim(&oid, "loop-02").unwrap() {
        if tid != "device-data" {
            post_with(&kit, &oid, &tid, "loop-02", json!(2), json!({}));
        }
        order.push(tid);
        assert!(order.len() < 200, "it does not settle: {order:?}");
    }
    let at = |t: &str| order.iter().position(|x| x == t).unwrap();
    // device-data stays on its lease: its reader comes after the work that does not read from it, but it does come
    assert!(at("physics-budget") > at("clear-rights") && at("physics-budget") > at("cost-schedule"), "{order:?}");
}

#[test]
fn test_change_order_refuses_and_writes_nothing_when_nothing_changed() {
    let kit = eng();
    let oid = new_order(&kit);
    let form = form_of(&kit, &oid);
    let count = messages(&kit, &oid).len();
    assert!(kit.change_order(&oid, &form).unwrap().is_empty());
    assert_eq!(kit.store.latest(&oid, "orders", "order/form").unwrap().unwrap().version, 1);
    assert_eq!(messages(&kit, &oid).len(), count);
    kit.store.update_order(&oid, OrderUpdate { status: Some(OrderStatus::Finished), ..Default::default() }).unwrap();
    let mut changed = form.clone();
    changed["budget_usd"] = json!(1);
    refused(kit.change_order(&oid, &changed), "This order is finished. Place a new one.");
}

#[test]
fn test_an_order_at_the_foundry_cannot_change() {
    // The foundry is checking files that were made for the order as it was.
    let kit = eng();
    let oid = new_order(&kit);
    manual_foundry_at_gate(&kit, &oid);
    let mut changed = form_of(&kit, &oid);
    changed["budget_usd"] = json!(1);
    refused(kit.change_order(&oid, &changed), "The files are at the foundry. Record its answer first.");
    assert!(!kit.state(&oid, "trace-ops").unwrap().stale);
}

#[test]
fn test_change_order_cuts_a_long_value_to_sixty_characters() {
    let kit = eng();
    let oid = new_order(&kit);
    let mut form = form_of(&kit, &oid);
    form["note"] = json!("x".repeat(100));
    kit.change_order(&oid, &form).unwrap();
    let last = messages(&kit, &oid).last().unwrap().clone();
    let shown = after(&last, "note none → ");
    let shown = shown.split(". Every result").next().unwrap();
    assert_eq!(shown.chars().count(), 60);
    assert!(shown.ends_with('…'));
}

#[test]
fn test_library_tools_and_journal_come_from_earlier_orders_and_nothing_hidden() {
    // Part 3. Oldest first, the newest copy wins. Tests, decisions and tripwires stay behind, and so do sealed items.
    let kit = eng();
    let old = new_order(&kit);
    let (rel, sha, n) = kit.stash_bytes(&old, "blocks", "good.py", b"print('good block')\n").unwrap();
    let good = json!({"description": "d", "files": [{"name": "good.py", "path": rel, "sha256": sha, "bytes": n}],
                      "task": "trace-ops", "rung": "spice"});
    kit.store.put_entry(&old, "library", "good", &good,
                        Put { author: "trace-ops", rung: Some("spice"), ..Default::default() }).unwrap();
    let (leak_rel, leak_sha, leak_n) = kit.stash_bytes(&old, "blocks", "leak.py", b"print('secret item text here')\n").unwrap();
    let leak = json!({"description": "d", "files": [{"name": "leak.py", "path": leak_rel, "sha256": leak_sha,
                                                    "bytes": leak_n}],
                      "task": "trace-ops", "rung": "spice"});
    put(&kit, &old, "library", "leak", leak, "trace-ops");
    let (tool_rel, tool_sha, _) = kit.stash_bytes(&old, "tools/my-tool", "my_tool.py", b"print('{}')\n").unwrap();
    let tool = json!({"name": "my-tool", "description": "a tool", "ruler": false, "status": "ready", "path": tool_rel,
                      "sha256": tool_sha, "builders": ["trace-ops"]});
    put(&kit, &old, "tools", "my-tool", tool, "trace-ops");
    let mut d = kit.task_def(&old, "trace-ops").unwrap();
    d.tools.push("my-tool".into());
    kit.store.update_order_task(&old, &d).unwrap();
    kit.forget_graph(&old);
    kit.journal(&old, "trace-ops", "a case that broke it", "case").unwrap();
    kit.journal(&old, "trace-ops", "a finding", "finding").unwrap();
    kit.journal(&old, "trace-ops", "a council note", "council").unwrap();
    put(&kit, &old, "tests", "trace-ops/open", json!({"text": "open"}), "checker");
    kit.store.put_entry(&old, "tests", "trace-ops/hidden", &json!({"text": "hidden"}),
                        Put { author: "checker", hidden: true, ..Default::default() }).unwrap();
    kit.store.put_entry(&old, "tests", "seal-tests/sealed/items", &json!({"items": ["secret item text here"]}),
                        Put { author: "factory", hidden: true, ..Default::default() }).unwrap();
    put(&kit, &old, "tests", "trace-ops/decision/1", json!({"choice": "x"}), "council");
    let new = new_order(&kit);
    let lib = kit.store.latest(&new, "library", "good").unwrap().unwrap();
    assert_eq!(lib.author, "factory");
    assert_eq!(lib.rung.as_deref(), Some("spice"));
    assert_eq!(lib.value["from"], json!({"order": old, "name": "Test order", "process": null}));
    assert_eq!(std::fs::read(kit.runs_dir.join(&new).join(&rel)).unwrap(), b"print('good block')\n");
    assert!(kit.store.latest(&new, "library", "leak").unwrap().is_none());
    assert_eq!(latest_value(&kit, &new, "tools", "my-tool")["from"]["order"], json!(old));
    assert!(kit.task_def(&new, "trace-ops").unwrap().tools.contains(&"my-tool".to_string()));
    let journal_keys = |oid: &str, only_case_and_finding: bool| {
        let mut keys: Vec<String> = kit
            .store
            .entries(oid, "journal", Find::default())
            .unwrap()
            .into_iter()
            .filter(|e| !only_case_and_finding || matches!(e.value["kind"].as_str(), Some("case") | Some("finding")))
            .map(|e| e.key.split_once('/').map_or(e.key.clone(), |p| p.1.to_string()))
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(journal_keys(&new, false), journal_keys(&old, true));
    let entries = kit.store.entries(&new, "journal", Find::default()).unwrap();
    assert!(entries.iter().all(|e| e.value["from"]["order"] == json!(old)));
    let mut findings: Vec<String> = entries.iter().filter(|e| e.value["text"] == "a finding").map(|e| e.author.clone()).collect();
    findings.sort();
    findings.dedup();
    assert_eq!(findings, ["trace-ops"]);
    assert!(kit.store.entries(&new, "tests", Find::default()).unwrap().is_empty());
    assert!(said(&kit, &new, "Order 2 starts with 1 library block, 1 tool and 2 journal entries from earlier orders."));
}

#[test]
fn test_a_live_order_never_starts_with_what_a_dry_run_made_up() {
    // And a dry run never starts with a live order's work. Each block keeps the order it was first made in.
    let kit = eng();
    let dry = new_order(&kit);
    library_block(&kit, &dry, "made-up", "d");
    kit.update_settings(&live("manual")).unwrap();
    let real_order = new_order(&kit);
    assert!(kit.store.entries(&real_order, "library", Find::default()).unwrap().is_empty());
    library_block(&kit, &real_order, "real", "d");
    let second = new_order(&kit);
    assert_eq!(keys_of(&kit, &second, "library"), ["real"]);
    let third = new_order(&kit); // it finds the block in both earlier live orders
    assert_eq!(latest_value(&kit, &third, "library", "real")["from"]["order"], json!(real_order));
    kit.update_settings(&Settings::default()).unwrap();
    let fourth = new_order(&kit);
    assert_eq!(keys_of(&kit, &fourth, "library"), ["made-up"]);
}

#[test]
fn test_words_that_hold_a_sealed_item_and_unfinished_tools_stay_behind() {
    // A sealed item may hide in a description or in a journal line, not only in a file.
    let kit = eng();
    let old = new_order(&kit);
    kit.store.put_entry(&old, "tests", "seal-tests/sealed/items", &json!({"items": ["secret item text here"]}),
                        Put { author: "factory", hidden: true, ..Default::default() }).unwrap();
    library_block(&kit, &old, "tells", "it answers: secret item text here");
    library_block(&kit, &old, "fine", "d");
    kit.journal(&old, "trace-ops", "it broke on: secret item text here", "case").unwrap();
    kit.journal(&old, "trace-ops", "it broke on a long prompt", "case").unwrap();
    let (rel, sha, _) = kit.stash_bytes(&old, "tools/half", "half.py", b"print('{}')\n").unwrap();
    put(&kit, &old, "tools", "half", json!({"name": "half", "status": "missing", "path": rel, "sha256": sha}), "factory");
    let new = new_order(&kit);
    assert_eq!(keys_of(&kit, &new, "library"), ["fine"]);
    let texts: Vec<String> = kit
        .store
        .entries(&new, "journal", Find::default())
        .unwrap()
        .iter()
        .map(|e| e.value["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(texts, ["it broke on a long prompt"]);
    assert!(kit.store.latest(&new, "tools", "half").unwrap().is_none());
}

#[test]
fn test_inheritance_is_skipped_when_a_file_changed() {
    // Part 3. A block whose file no longer matches its sha256 is left out.
    let kit = eng();
    let old = new_order(&kit);
    let (rel, sha, n) = kit.stash_bytes(&old, "blocks", "b.py", b"print(1)\n").unwrap();
    let block = json!({"description": "d", "files": [{"name": "b.py", "path": rel, "sha256": sha, "bytes": n}]});
    put(&kit, &old, "library", "b", block, "trace-ops");
    std::fs::write(kit.runs_dir.join(&old).join(&rel), b"print('changed')\n").unwrap();
    let new = new_order(&kit);
    assert!(kit.store.latest(&new, "library", "b").unwrap().is_none());
    assert!(!messages(&kit, &new).iter().any(|m| m.contains("starts with")));
}

#[test]
fn test_a_changed_ruler_tests_every_posted_task_that_lists_it_in_one_event() {
    // Part 4. The task that asked is left out; the event names what was judged.
    let kit = eng();
    let tmp = tempfile::tempdir().unwrap();
    let oid = new_order(&kit);
    let src = tmp.path().join("check_trace.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    kit.register_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Checks the trace.").unwrap();
    claim_post(&kit, &oid, "trace-ops");
    let src2 = tmp.path().join("check_trace2.py");
    std::fs::write(&src2, "print('{\"ok\": 1}')\n").unwrap();
    let mut d = kit.task_def(&oid, "trace-ops").unwrap(); // trace-ops lists the ruler too, so it judged the ruler
    d.tools.push("trace-requirements".into());
    kit.store.update_order_task(&oid, &d).unwrap();
    kit.forget_graph(&oid);
    let before = messages(&kit, &oid).len();
    let record = json!({"id": 7, "reopen": []});
    assert!(kit.change_ruler(&oid, "freeze-spec", "trace-requirements", &src2, "Stricter.", &record).unwrap());
    let new = &messages(&kit, &oid)[before..];
    assert_eq!(new, ["The council accepted freeze-spec's change to the ruler trace-requirements. What it judged is tested \
                      again: trace-ops."]);
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
}

#[test]
fn test_an_update_of_the_factory_brings_its_own_ruler_into_an_order_that_runs() {
    // F31: the order had locked the ruler as it was when the order was placed, so every later try failed its test with
    // "A ruler was changed" although nobody had touched it.
    let sha = std::sync::Arc::new(std::sync::Mutex::new("old".to_string()));
    let now = sha.clone();
    let kit = eng_with_tools(Settings::default(), move |bp| {
        std::sync::Arc::new(OwnTool { rest: FakeTools(bp), name: "trace-requirements", sha: now })
    });
    let oid = new_order(&kit);
    let mut d = kit.task_def(&oid, "trace-ops").unwrap(); // so one posted task was judged with the ruler
    d.tools.push("trace-requirements".into());
    kit.store.update_order_task(&oid, &d).unwrap();
    kit.forget_graph(&oid);
    work(&kit, &oid, &[]);
    for done in ["trace-ops", "define-evals"] {
        assert!(kit.state(&oid, done).unwrap().result_version >= 1, "{done}");
    }
    let locked = || kit.store.latest(&oid, "tools", "trace-requirements").unwrap().unwrap();

    // nothing changed: nothing is written, and nothing is said
    let before = messages(&kit, &oid).len();
    assert!(kit.check_own_tools(&oid).unwrap().is_empty());
    assert_eq!((locked().version, messages(&kit, &oid).len()), (1, before));

    *sha.lock().unwrap() = "new".into();
    assert_eq!(kit.check_own_tools(&oid).unwrap(), ["trace-requirements"]);
    assert_eq!((locked().value["sha256"].as_str(), locked().author.as_str()), (Some("new"), "factory"));
    assert_eq!(messages(&kit, &oid)[before..], ["The factory was updated. New version of its own tools: trace-requirements. \
                                                 What they judged is tested again: trace-ops."]);
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
    assert!(!kit.state(&oid, "define-evals").unwrap().stale); // it never used the ruler
    assert!(kit.check_own_tools(&oid).unwrap().is_empty()); // said once
}

#[test]
fn test_an_update_of_the_factory_leaves_a_ruler_that_was_changed_in_the_order_alone() {
    let sha = std::sync::Arc::new(std::sync::Mutex::new("old".to_string()));
    let now = sha.clone();
    let kit = eng_with_tools(Settings::default(), move |bp| {
        std::sync::Arc::new(OwnTool { rest: FakeTools(bp), name: "trace-requirements", sha: now })
    });
    let tmp = tempfile::tempdir().unwrap();
    let oid = new_order(&kit);
    claim_post(&kit, &oid, "trace-ops");
    let src = tmp.path().join("check_trace.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    assert!(kit.change_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Stricter.", &json!({"id": 7, "reopen": []})).unwrap());
    let voted = kit.store.latest(&oid, "tools", "trace-requirements").unwrap().unwrap().value;
    *sha.lock().unwrap() = "new".into();
    assert!(kit.check_own_tools(&oid).unwrap().is_empty());
    assert_eq!(kit.store.latest(&oid, "tools", "trace-requirements").unwrap().unwrap().value, voted);
}

#[test]
fn test_a_tool_version_change_reruns_the_tasks_whose_redo_says_so() {
    // Part 5. flow-check's redo says a tool version changes, and it lists read-pdk, so it goes stale.
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access", "sign-tapeout"], &[]);
    assert!(!kit.state(&oid, "flow-check").unwrap().stale);
    kit.stale_on_tool_change(&oid, Some(&["read-pdk".to_string()]), Some("device-data")).unwrap();
    assert!(kit.state(&oid, "flow-check").unwrap().stale);
    assert!(!kit.state(&oid, "device-data").unwrap().stale);
    assert!(kit.stale_on_tool_change(&oid, Some(&["check-rules".to_string()]), Some("flow-check")).unwrap().is_empty());
}

#[test]
fn test_a_ruler_that_another_checker_writes_reruns_the_task_whose_redo_says_so() {
    // Part 5, the ruler hook. flow-check posted while check-rules was missing; mvm-layout's checker then writes it.
    let kit = eng();
    let tmp = tempfile::tempdir().unwrap();
    let oid = new_order(&kit);
    let mut st = kit.state(&oid, "flow-check").unwrap();
    st.status = Status::Done;
    st.result_version = 1;
    kit.store.save_state(&st).unwrap();
    let src = tmp.path().join("check_rules.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    assert!(kit.register_ruler(&oid, "mvm-layout", "check-rules", &src, "Runs the rule deck.").unwrap());
    assert!(kit.state(&oid, "flow-check").unwrap().stale);
}

#[test]
fn test_the_process_kit_change_reruns_flow_check_and_is_not_a_tool() {
    // Part 5. The first look only stores; a changed version reruns flow-check; the key never counts as a move.
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access", "sign-tapeout"], &[]);
    assert!(kit.check_machine(&oid, &json!({"ngspice": "42"})).unwrap().is_empty());
    assert!(!messages(&kit, &oid).iter().any(|m| m.contains("This computer changed")));
    assert!(kit.check_machine(&oid, &json!({"ngspice": "42"})).unwrap().is_empty());
    assert_eq!(kit.check_machine(&oid, &json!({"ngspice": "43"})).unwrap(), ["ngspice"]);
    assert_eq!(messages(&kit, &oid).last().unwrap(), "This computer changed: ngspice 42 → 43. flow-check runs again.");
    assert!(kit.state(&oid, "flow-check").unwrap().stale);
    let versions = kit.store.latest(&oid, "tools", "machine/versions").unwrap().unwrap();
    assert_eq!(versions.value, json!({"ngspice": "43"}));
    assert_eq!(versions.author, "factory");
    assert!(crate::inputs::never_moves("machine/versions"));
}

#[test]
fn test_a_rung_above_the_tasks_own_is_kept_at_its_rung_with_one_error() {
    // Part 6. define-evals is a ref task: it may post guess or model, never spice.
    let kit = eng();
    let oid = new_order(&kit);
    let reference = kit.task_def(&oid, "define-evals").unwrap();
    let guess = kit.task_def(&oid, "set-targets").unwrap();
    let rung = |d: &factory_core::contracts::TaskDef, r: Option<&str>| crate::post::rung_for(d, r);
    let got: Vec<Option<String>> = ["spice", "model", "ref", "guess"].iter().map(|r| rung(&reference, Some(r))).collect();
    assert_eq!(got, [Some("ref".into()), Some("model".into()), Some("ref".into()), Some("guess".into())]);
    assert_eq!(rung(&reference, None).as_deref(), Some("ref"));
    let got: Vec<Option<String>> = ["model", "guess", "ref"].iter().map(|r| rung(&guess, Some(r))).collect();
    assert_eq!(got, [Some("guess".into()), Some("guess".into()), Some("guess".into())]);
    take(&kit, &oid, "define-evals");
    let ans = json!({"summary": "s", "numbers": [{"name": "x", "value": 1, "rung": "spice"}], "artifacts": [],
                     "library": [], "requests": [], "tools": [], "journal": [], "decision_needed": null});
    let used = kit.state(&oid, "define-evals").unwrap().claim_inputs;
    kit.post(&oid, "define-evals", "loop-01", None, &ans, &used, None, false).unwrap();
    assert_eq!(find_latest(&kit, &oid, "define-evals/x").unwrap().rung.as_deref(), Some("ref"));
    let said_count = messages(&kit, &oid)
        .iter()
        .filter(|m| *m == "define-evals claimed a rung it does not reach for x. They are kept at ref.")
        .count();
    assert_eq!(said_count, 1);
}

#[test]
fn test_a_number_outside_the_band_reopens_the_estimates_task() {
    // Part 7. The band is stored beside the notes; a measurement outside it reopens the estimate's task.
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 10, Some("nJ"), Some((5, 8)));
    assert_eq!(latest_value(&kit, &oid, "orders", "trace-ops/bands"), json!({"x": [5.0, 8.0]}));
    measure(&kit, &oid, 12, "nJ");
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
    assert!(!kit.state(&oid, "define-evals").unwrap().stale);
    assert!(crate::inputs::never_moves("trace-ops/bands"));
    assert!(messages(&kit, &oid).contains(&"define-evals measured trace-ops/x outside its band. trace-ops runs again.".to_string()));
    let events = kit.store.events(&oid, 0, 10000, false).unwrap();
    assert!(events.iter().any(|e| e.data == json!({"band": "trace-ops/x"})));
}

#[test]
fn test_a_bad_band_is_ignored_and_a_value_inside_the_band_reopens_nothing() {
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 10, Some("nJ"), Some((9, 3))); // low above high: not a band
    assert!(kit.store.latest(&oid, "orders", "trace-ops/bands").unwrap().is_none());
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 10, Some("nJ"), Some((5, 8)));
    for value in [6, 5, 8] {
        // the ends belong to the band
        kit.band_check(&oid, "define-evals", "trace-ops/x", &json!(value), None, None).unwrap();
    }
    measure(&kit, &oid, 6, "nJ");
    assert!(!kit.state(&oid, "trace-ops").unwrap().stale);
}

#[test]
fn test_units_that_differ_are_not_compared() {
    // Part 7 (coordinator rule). A value in nJ is never checked against a band in pJ, and the same units are.
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 6, Some("pJ"), Some((5, 8)));
    kit.band_check(&oid, "define-evals", "trace-ops/x", &json!(12), Some("nJ"), None).unwrap();
    let st = kit.state(&oid, "trace-ops").unwrap();
    assert!(!st.stale && st.reopened.is_empty());
    let texts: Vec<String> = kit
        .store
        .entries(&oid, "journal", Find { author: Some("define-evals"), ..Default::default() })
        .unwrap()
        .iter()
        .map(|e| e.value["text"].as_str().unwrap().to_string())
        .collect();
    assert!(texts.contains(&"define-evals measured trace-ops/x in nJ, but its band is in pJ, so they were not compared.".to_string()));
    kit.band_check(&oid, "define-evals", "trace-ops/x", &json!(12), Some("pJ"), None).unwrap();
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
}

#[test]
fn test_a_unit_that_is_missing_is_compared_as_before() {
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 6, None, Some((5, 8)));
    measure(&kit, &oid, 12, "nJ");
    assert!(kit.state(&oid, "trace-ops").unwrap().stale);
}

#[test]
fn test_a_task_is_never_reopened_for_its_own_estimate() {
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 10, Some("nJ"), Some((5, 8)));
    kit.band_check(&oid, "trace-ops", "trace-ops/x", &json!(12), Some("nJ"), None).unwrap();
    assert!(kit.state(&oid, "trace-ops").unwrap().reopened.is_empty());
}

#[test]
fn test_only_a_better_founded_number_reopens_an_estimate() {
    // F30: a cost sheet's rough cell size once sent the whole physics budget back to work.
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    let estimate = json!([{"name": "x", "value": 6, "unit": "um2", "rung": "guess", "band": [5, 8]}]);
    post_with(&kit, &oid, "trace-ops", "loop-01", json!(1), json!({"numbers": estimate}));
    let check = |rung: &str| kit.band_check(&oid, "define-evals", "trace-ops/x", &json!(12), Some("um2"), Some(rung)).unwrap();
    check("guess");
    let st = kit.state(&oid, "trace-ops").unwrap();
    assert!(!st.stale && st.reopened.is_empty());
    let found = kit.store.entries(&oid, "journal", Find { author: Some("define-evals"), ..Default::default() }).unwrap();
    let text = "define-evals gives trace-ops/x as 12 um2, outside the band 5.0 to 8.0 that trace-ops assumed. \
                A guess does not correct a guess, so trace-ops does not run again.";
    assert!(found.iter().any(|e| e.value["text"] == json!(text)), "{found:?}");
    for rung in ["model", "ref"] {      // a simulation, and a published measurement
        check(rung);
        assert!(!kit.state(&oid, "trace-ops").unwrap().reopened.is_empty(), "{rung}");
        let mut st = kit.state(&oid, "trace-ops").unwrap();
        (st.stale, st.reopened) = (false, vec![]);
        kit.store.save_state(&st).unwrap();
    }
}

#[test]
fn test_a_band_reopens_at_most_three_times_per_estimate() {
    // Part 7. The fourth outside value is only a finding.
    let kit = eng();
    let oid = new_order(&kit);
    post_estimate(&kit, &oid, 10, Some("nJ"), Some((5, 8)));
    for _ in 0..4 {
        kit.band_check(&oid, "define-evals", "trace-ops/x", &json!(12), Some("nJ"), None).unwrap();
    }
    let reopened = "define-evals measured trace-ops/x outside its band. trace-ops runs again.";
    assert_eq!(messages(&kit, &oid).iter().filter(|m| *m == reopened).count(), 3);
    let finding = "define-evals measured trace-ops/x outside its band again. It was reopened 3 times for this already.";
    let texts: Vec<String> = kit
        .store
        .entries(&oid, "journal", Find { author: Some("define-evals"), ..Default::default() })
        .unwrap()
        .iter()
        .map(|e| e.value["text"].as_str().unwrap().to_string())
        .collect();
    assert!(texts.iter().any(|t| t == finding));
}

#[test]
fn test_the_fallback_starts_with_the_runner_up_of_the_newest_decision() {
    // Part 8. The task's own decision first; a need's decision when the task has none.
    let kit = eng();
    let oid = new_order(&kit);
    kit.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "use the table"})).unwrap();
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().approach_hint.as_deref(), Some("use the table"));
    let decision = json!({"question": "Which?", "choice": "A", "argument": "A is simpler", "runner_up": "B, a bias-first sizing"});
    kit.apply_decision(&oid, "trace-ops", &decision).unwrap();
    assert_eq!(kit.runner_up(&oid, "trace-ops").unwrap(),
               Some(json!({"task": "trace-ops", "question": "Which?", "runner_up": "B, a bias-first sizing"})));
    kit.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "use the table"})).unwrap();
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().approach_hint.as_deref(),
               Some("The fallback is: B, a bias-first sizing. use the table"));
    kit.apply_decision(&oid, "set-targets", &json!({"question": "Q?", "choice": "C", "argument": "", "runner_up": "D"})).unwrap();
    assert_eq!(kit.runner_up(&oid, "set-targets").unwrap(), Some(json!({"task": "set-targets", "question": "Q?", "runner_up": "D"})));
}

#[test]
fn test_a_need_decision_gives_the_fallback_hint_its_runner_up() {
    // Part 8. profile-ranges needs trace-ops, so trace-ops' runner-up is its fallback.
    let kit = eng();
    let oid = new_order(&kit);
    kit.apply_decision(&oid, "trace-ops", &json!({"question": "Which?", "choice": "A", "argument": "", "runner_up": "B"})).unwrap();
    kit.apply_council(&oid, "profile-ranges", &json!({"choice": "the fallback", "argument": "try again"})).unwrap();
    assert_eq!(kit.state(&oid, "profile-ranges").unwrap().approach_hint.as_deref(), Some("The fallback is: B. try again"));
}

#[test]
fn test_a_signature_shows_each_needs_newest_decision() {
    // Part 9. covers() adds the newest council decision of each need, or None.
    let kit = eng();
    let oid = new_order(&kit);
    assert!(kit.covers(&oid, "set-targets").unwrap().iter().all(|c| c["decision"].is_null()));
    let decision = json!({"question": "Q?", "choice": "C", "argument": "why", "tripwire": "t"});
    kit.apply_decision(&oid, "define-evals", &decision).unwrap();
    let covers = kit.covers(&oid, "set-targets").unwrap();
    let got = covers.iter().find(|c| c["task"] == "define-evals").unwrap();
    assert_eq!(got["decision"], decision);
}

#[test]
fn test_the_manual_foundry_needs_checksums_or_none_shown() {
    // Part 9. Checksums are checked against the signed files; the record says what the foundry showed.
    let kit = eng();
    let oid = new_order(&kit);
    manual_foundry_at_gate(&kit, &oid);
    refused(kit.foundry_result(&oid, "foundry-accept", true, "ok", None, false),
            "Paste the checksums the foundry shows, or say that it shows none.");
    let fake = "ab".repeat(32);
    refused(kit.foundry_result(&oid, "foundry-accept", true, "ok", Some(&fake), false),
            "The foundry holds a file that was not signed: ");
    kit.foundry_result(&oid, "foundry-accept", true, "ok", None, true).unwrap();
    assert_eq!(latest_value(&kit, &oid, "orders", "foundry-accept/accepted")["checksums"], "the foundry showed none");
}

#[test]
fn test_the_checksums_must_cover_every_signed_gds_file() {
    // Part 9. A signed .gds file with no checksum shown is refused, and a matching set is accepted.
    let kit = eng();
    let oid = new_order(&kit);
    manual_foundry_at_gate(&kit, &oid);
    // the files the foundry was given: what Ada signed for sign-tapeout (its signature holds them)
    let signed = json!([{"task": "finish-gdsii", "name": "chip.GDS", "sha256": "ab".repeat(32)},
                        {"task": "finish-gdsii", "name": "notes.txt", "sha256": "cd".repeat(32)}]);
    let signature = json!({"signer": "Ada", "note": "", "signed_at": 0.0, "covers": {}, "files": signed});
    put(&kit, &oid, "orders", "sign-tapeout/signature", signature, "person");
    refused(kit.foundry_result(&oid, "foundry-accept", true, "ok", Some(&"cd".repeat(32)), false),
            "The foundry shows no checksum for chip.GDS.");
    let both = format!("{}\n{}", "ab".repeat(32), "cd".repeat(32));
    kit.foundry_result(&oid, "foundry-accept", true, "ok", Some(&both), false).unwrap();
    assert_eq!(latest_value(&kit, &oid, "orders", "foundry-accept/accepted")["checksums"], "all equal the signed ones");
}

#[test]
fn test_requests_no_lab_task_answers_are_done_when_their_tasks_post() {
    // Part 10. A planned request is done once every task it names has posted.
    let kit = eng();
    let oid = new_order(&kit);
    put(&kit, &oid, "requests", "Q-90", json!({"status": "planned", "tasks": ["trace-ops", "define-evals"]}), "factory");
    lease(&kit, &oid, "trace-ops", "loop-01");
    post_task(&kit, &oid, "trace-ops");
    assert_eq!(latest_value(&kit, &oid, "requests", "Q-90")["status"], "planned");
    lease(&kit, &oid, "define-evals", "loop-01");
    post_task(&kit, &oid, "define-evals");
    assert_eq!(latest_value(&kit, &oid, "requests", "Q-90")["status"], "done");
    put(&kit, &oid, "requests", "Q-91", json!({"status": "planned", "tasks": []}), "factory");
    kit.finish_planned(&oid).unwrap();
    assert_eq!(latest_value(&kit, &oid, "requests", "Q-91")["status"], "planned"); // nothing posted for it
}

#[test]
fn test_stage_money_caps_the_task_and_its_stage() {
    // Part 11. A posted spend cap for the stage; money_left takes the smaller room; the stage can end a try.
    let kit = eng();
    let oid = new_order(&kit);
    let stage = stage_of(&kit, &oid, "trace-ops");
    take(&kit, &oid, "trace-ops");
    kit.add_spend(&oid, "trace-ops", 3.0, true).unwrap();
    put(&kit, &oid, "orders", &format!("trace-ops/spend_cap_{stage}_usd"), json!(10), "trace-ops");
    assert_eq!(kit.stage_money(&oid).unwrap()[stage.as_str()], StageMoney { spent: 3.0, cap: Some(10.0) });
    assert!((kit.money_left(&oid, "trace-ops").unwrap() - 2.0).abs() < 1e-9);
    put(&kit, &oid, "orders", &format!("trace-ops/spend_cap_{stage}_usd"), json!(4), "trace-ops");
    assert!((kit.money_left(&oid, "trace-ops").unwrap() - 1.0).abs() < 1e-9); // the stage's room is the smaller one
    put(&kit, &oid, "orders", &format!("trace-ops/spend_cap_{stage}_usd"), json!(10), "trace-ops");
    assert_eq!(kit.snapshot(&oid, 0).unwrap()["stages"][stage.as_str()]["cap"], json!(10.0));
    kit.add_spend(&oid, "trace-ops", 7.0, false).unwrap();
    assert_eq!(kit.fail_try(&oid, "trace-ops", "loop-01", "case", None, "case").unwrap(), "council");
}

#[test]
fn test_a_cap_that_is_not_a_positive_number_does_not_count() {
    let kit = eng();
    let oid = new_order(&kit);
    let stage = stage_of(&kit, &oid, "trace-ops");
    put(&kit, &oid, "orders", &format!("trace-ops/spend_cap_{stage}_usd"), json!(0), "trace-ops");
    assert_eq!(kit.stage_money(&oid).unwrap()[stage.as_str()].cap, None);
}

#[test]
fn test_more_budget_raises_the_stage_cap_to_the_larger_room() {
    let kit = eng();
    let oid = new_order(&kit);
    let stage = stage_of(&kit, &oid, "trace-ops");
    put(&kit, &oid, "orders", &format!("trace-ops/spend_cap_{stage}_usd"), json!(10), "trace-ops");
    kit.add_spend(&oid, "trace-ops", 10.0, false).unwrap();
    kit.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "argument": "more money"})).unwrap();
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().cap_usd, 10.0);
    // max(2 * 10, 10 spent + the task's new cap 10)
    assert_eq!(kit.stage_money(&oid).unwrap()[stage.as_str()].cap, Some(20.0));
    let cap_key = format!("stage-cap/{stage}");
    assert_eq!(kit.store.latest(&oid, "orders", &cap_key).unwrap().unwrap().author, "council");
    assert!(crate::inputs::never_moves(&cap_key));
}

#[test]
fn test_a_new_maker_tool_version_reruns_a_posted_task_whose_redo_says_so() {
    // Part 5, the post hook. flow-check lists trace-model and its redo says a tool version changes.
    let kit = eng();
    let tmp = tempfile::tempdir().unwrap();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access", "sign-tapeout"], &[]);
    let mut d = kit.task_def(&oid, "flow-check").unwrap();
    d.tools.push("trace-model".into());
    kit.store.update_order_task(&oid, &d).unwrap();
    kit.forget_graph(&oid);
    kit.store.update_order(&oid, OrderUpdate { status: Some(OrderStatus::Running), ..Default::default() }).unwrap(); // a finished order hands out no work: reopen it for the test
    let mut st = kit.state(&oid, "trace-ops").unwrap();
    st.stale = true; // trace-ops reruns, so it may post a new tool
    kit.store.save_state(&st).unwrap();
    kit.refresh_all(&oid).unwrap();
    lease(&kit, &oid, "trace-ops", "loop-01");
    let approach = tmp.path().join("maker");
    std::fs::create_dir(&approach).unwrap();
    std::fs::write(approach.join("m.py"), "print('{}')\n").unwrap();
    let tools = json!({"tools": [{"name": "trace-model", "file": "m.py", "description": "a new version"}]});
    let ans = answer(&kit, &oid, "trace-ops", json!(2), tools);
    let used = kit.state(&oid, "trace-ops").unwrap().claim_inputs;
    kit.post(&oid, "trace-ops", "loop-01", None, &ans, &used, Some(&approach), false).unwrap();
    assert_eq!(latest_value(&kit, &oid, "tools", "trace-model")["description"], "a new version");
    assert!(kit.state(&oid, "flow-check").unwrap().stale);
    assert!(!kit.state(&oid, "trace-ops").unwrap().stale); // the poster is not reopened for its own tool
}

#[test]
fn test_a_closing_council_sits_again_once_all_before_it_stands_still() {
    // Round 7. What the council named is redone, and so is what stands on it. When the last of them is done, also with
    // the same numbers as before, predict-lock is tested again. Nobody can sign in between.
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    assert_eq!(status_of(&kit, &oid, "sign-tapeout"), Status::Person);
    for tid in ["fault-sim", "pad-ring"] {
        let mut st = kit.state(&oid, tid).unwrap();
        st.stale = true;
        kit.store.save_state(&st).unwrap();
    }
    kit.sit_again(&oid, "predict-lock").unwrap();
    kit.refresh(&oid).unwrap();
    for tid in ["pad-ring", "fault-sim"] {
        assert!(!kit.state(&oid, "predict-lock").unwrap().stale);
        assert_eq!(status_of(&kit, &oid, "sign-tapeout"), Status::Blocked);
        lease(&kit, &oid, tid, "loop-01");
        post_task(&kit, &oid, tid); // the same numbers as before: nothing moves
        kit.refresh(&oid).unwrap();
    }
    let st = kit.state(&oid, "predict-lock").unwrap();
    assert!(st.stale && !st.sit_owed);
    assert_eq!(status_of(&kit, &oid, "sign-tapeout"), Status::Blocked);
    lease(&kit, &oid, "predict-lock", "loop-01");
    post_task(&kit, &oid, "predict-lock");
    assert_eq!(status_of(&kit, &oid, "predict-lock"), Status::Done, "it sits once, not for ever");
    assert_eq!(status_of(&kit, &oid, "sign-tapeout"), Status::Person);
}

#[test]
fn test_a_request_for_what_another_task_makes_links_the_two_and_starts_no_lab_task() {
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    post_task(&kit, &oid, "trace-ops");
    let before = kit.task_defs(&oid).unwrap().len();
    let key = kit.open_request(&oid, "trace-ops", "answer", "The list of prior chips", "Which chips?", Some("survey-prior")).unwrap();
    let e = latest_value(&kit, &oid, "requests", &key);
    assert_eq!(e["status"], "planned");
    assert!(e["lab_task"].is_null());
    assert_eq!(e["tasks"], json!(["survey-prior"]));
    assert_eq!(kit.task_defs(&oid).unwrap().len(), before, "survey-prior makes it already");
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().extra_uses, ["survey-prior"]);
    let status = status_of(&kit, &oid, "survey-prior").as_str();
    assert_eq!(kit.asked_for(&oid, "trace-ops").unwrap(),
               [format!("{key}: The list of prior chips (survey-prior, {status})")]);
    assert_eq!(messages(&kit, &oid).last().unwrap(),
               "trace-ops asked for The list of prior chips. survey-prior makes it, so trace-ops runs again on what survey-prior \
                posts.");
    assert!(!kit.state(&oid, "trace-ops").unwrap().stale);
    lease(&kit, &oid, "survey-prior", "loop-01");
    post_task(&kit, &oid, "survey-prior");
    assert!(kit.state(&oid, "trace-ops").unwrap().stale, "it runs again on the survey's numbers");
    assert_eq!(latest_value(&kit, &oid, "requests", &key)["status"], "done");
}

#[test]
fn test_a_question_to_a_task_that_had_posted_already_sends_it_back() {
    // cost-schedule had read clear-rights and asked for more. It was marked done at once and nobody answered (F25)
    let kit = eng();
    let oid = new_order(&kit);
    for tid in ["survey-prior", "clear-rights"] {
        lease(&kit, &oid, tid, "loop-01");
        post_task(&kit, &oid, tid);
    }
    let ask = |title: &str| {
        lease(&kit, &oid, "cost-schedule", "loop-01");
        let request = json!([{"kind": "answer", "title": title, "detail": "The blocks are in SRAM.", "made_by": "clear-rights"}]);
        post_with(&kit, &oid, "cost-schedule", "loop-01", json!(1), json!({"requests": request}));
        let entries = kit.store.entries(&oid, "requests", Find::default()).unwrap();
        entries.into_iter().find(|e| e.value["title"] == title).expect("the request").value
    };
    // it had not read clear-rights yet: the two are linked, and it reads the result that is there
    assert_eq!(ask("Is the licence clear?")["status"], "done");
    assert!(!kit.state(&oid, "clear-rights").unwrap().stale);
    // now it has read it, and asks for more
    assert_eq!(ask("Are weights in SRAM clear?")["status"], "planned");
    let st = kit.state(&oid, "clear-rights").unwrap();
    assert!(st.stale);
    assert_eq!(st.reopened[0]["question"], "cost-schedule asks: Are weights in SRAM clear?");
    assert_eq!(st.reopened[0]["argument"], "The blocks are in SRAM.");
    assert!(said(&kit, &oid, "cost-schedule asked for Are weights in SRAM clear?. clear-rights had posted already, so it is sent back \
                              with the question."));
    lease(&kit, &oid, "clear-rights", "loop-01");
    post_with(&kit, &oid, "clear-rights", "loop-01", json!(2), json!({}));
    let entries = kit.store.entries(&oid, "requests", Find::default()).unwrap();
    assert!(entries.iter().filter(|e| e.value["from_task"] == "cost-schedule").all(|e| e.value["status"] == "done"));
    assert!(kit.state(&oid, "cost-schedule").unwrap().stale, "it reads the answer");
    // two questions of one task may do that, no more
    ask("A second question?");
    lease(&kit, &oid, "clear-rights", "loop-01");
    post_with(&kit, &oid, "clear-rights", "loop-01", json!(3), json!({}));
    ask("A third question?");
    assert!(!kit.state(&oid, "clear-rights").unwrap().stale);
}

#[test]
fn test_a_request_to_a_task_that_stands_on_the_one_that_asks_is_only_noted() {
    // They would wait for each other.
    let kit = eng();
    let oid = new_order(&kit);
    assert!(kit.task_def(&oid, "profile-ranges").unwrap().needs.contains(&"trace-ops".to_string()));
    let key = kit.open_request(&oid, "trace-ops", "answer", "The ranges", "Which?", Some("profile-ranges")).unwrap();
    assert_eq!(latest_value(&kit, &oid, "requests", &key)["status"], "noted");
    assert!(kit.state(&oid, "trace-ops").unwrap().extra_uses.is_empty());
    assert_eq!(kit.asked_for(&oid, "trace-ops").unwrap(), [format!("{key}: The ranges (noted)")]);
}

#[test]
fn test_an_input_is_not_linked_twice_and_an_unknown_maker_leaves_an_ordinary_request() {
    let kit = eng();
    let oid = new_order(&kit);
    assert!(kit.task_def(&oid, "run-reference").unwrap().uses.contains(&"define-evals".to_string()));
    kit.open_request(&oid, "run-reference", "answer", "The scorecard", "Which prompts?", Some("define-evals")).unwrap();
    assert!(kit.state(&oid, "run-reference").unwrap().extra_uses.is_empty());
    for (n, wrong) in ["nobody", "run-reference", "sign-access", ""].iter().enumerate() {
        let title = format!("Need {}", "abcd".chars().nth(n).unwrap());
        let key = kit.open_request(&oid, "run-reference", "answer", &title, "?", Some(wrong)).unwrap();
        let lab = latest_value(&kit, &oid, "requests", &key)["lab_task"].clone();
        assert_eq!(lab, json!(format!("lab-q{}", &key[2..])), "{wrong}");
    }
}

#[test]
fn test_the_council_can_let_a_requested_lab_task_go_and_the_order_goes_on() {
    // A request for something this computer lacks must not stop the order: no request goes to a person.
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    let requests = json!({"requests": [{"kind": "tool", "title": "A GPU", "detail": "To measure tokens/J."}]});
    post_with(&kit, &oid, "trace-ops", "loop-01", json!(1), requests);
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().extra_uses, ["lab-q24"]);
    assert!(kit.optional(&oid, "lab-q24").unwrap() && !kit.optional(&oid, "trace-ops").unwrap());
    take_as(&kit, &oid, "lab-q24", "loop-02");
    kit.apply_council(&oid, "lab-q24", &json!({"choice": "the fallback", "argument": "There is no GPU here."})).unwrap();
    let st = kit.state(&oid, "lab-q24").unwrap();
    assert_eq!(st.status, Status::Done);
    assert!(st.lease.is_none());
    assert_eq!(st.max_tries, 3);
    assert_eq!(messages(&kit, &oid).last().unwrap(), "The council let lab-q24 go. The order goes on without it.");
    let trace = kit.state(&oid, "trace-ops").unwrap();
    assert!(trace.extra_uses.is_empty() && !trace.stale);
    let e = latest_value(&kit, &oid, "requests", "Q-24");
    assert_eq!(e["status"], "noted");
    assert_eq!(e["let_go"], "There is no GPU here.");
    assert_eq!(kit.asked_for(&oid, "trace-ops").unwrap(), ["Q-24: A GPU (the council let it go: There is no GPU here.)"]);
    assert_eq!(latest_value(&kit, &oid, "library", "lab-q24/summary"),
               json!("Not made. The council let this request go: There is no GPU here."));
    // what the loops took on the way to these two
    let tids: Vec<String> = kit.task_defs(&oid).unwrap().keys().cloned().collect();
    for tid in tids {
        if let Some(loop_id) = kit.state(&oid, &tid).unwrap().lease {
            kit.release(&oid, &tid, &loop_id, "not now").unwrap();
        }
    }
    drive_until(&kit, &oid, &["sign-access", "sign-tapeout"], &[]);
    assert_eq!(order_status(&kit, &oid), OrderStatus::Finished);
}

#[test]
fn test_only_a_lab_task_that_never_posted_can_be_let_go() {
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    kit.apply_council(&oid, "trace-ops", &json!({"choice": "the fallback", "argument": "Take the plain way."})).unwrap();
    let st = kit.state(&oid, "trace-ops").unwrap();
    assert_eq!(st.status, Status::Active);
    assert_eq!(st.max_tries, 5);
    assert_eq!(st.approach_hint.as_deref(), Some("Take the plain way."));
    let requests = json!({"requests": [{"kind": "answer", "title": "A value", "detail": "Which?"}]});
    post_with(&kit, &oid, "trace-ops", "loop-01", json!(1), requests);
    take_as(&kit, &oid, "lab-q24", "loop-02");
    post_with(&kit, &oid, "lab-q24", "loop-02", json!(1), json!({}));
    assert!(!kit.optional(&oid, "lab-q24").unwrap(), "trace-ops may stand on it now");
}

#[test]
fn test_a_makers_request_keeps_who_makes_it_and_an_empty_unit_is_none() {
    let kit = eng();
    let oid = new_order(&kit);
    take(&kit, &oid, "trace-ops");
    let extra = json!({
        "numbers": [{"name": "count", "value": 3, "unit": "", "rung": null, "page": null, "note": ""}],
        "requests": [{"kind": "answer", "title": "Prior chips", "detail": "Which?", "made_by": "survey-prior"}]});
    post_with(&kit, &oid, "trace-ops", "loop-01", json!(1), extra);
    assert_eq!(kit.state(&oid, "trace-ops").unwrap().extra_uses, ["survey-prior"]);
    let page = kit.home_page(&oid, "trace-ops").unwrap().unwrap();
    assert!(kit.store.latest(&oid, &page, "trace-ops/count").unwrap().unwrap().unit.is_none());
}

#[test]
fn test_a_lab_tasks_own_numbers_stay_with_its_order_and_its_block_goes_along() {
    // Lab tasks write their numbers and summary on the library page too. A second order crashed on them.
    let kit = eng();
    let old = new_order(&kit);
    library_block(&kit, &old, "lab-kv-block", "d");
    kit.store.put_entry(&old, "library", "lab-kv/gain", &json!(3), Put { author: "lab-kv", rung: Some("spice"), ..Default::default() })
        .unwrap();
    put(&kit, &old, "library", "lab-kv/summary", json!("Made it."), "lab-kv");
    put(&kit, &old, "library", "lab-kv/artifacts", json!({"files": []}), "lab-kv");
    let new = new_order(&kit);
    assert_eq!(keys_of(&kit, &new, "library"), ["lab-kv-block"]);
}

#[test]
fn test_an_order_with_work_in_it_never_turns_from_dry_to_live_or_back() {
    // Else made-up results end as "a printable chip" and reach the library of live orders.
    let kit = eng();
    let oid = new_order(&kit);
    kit.update_order_settings(&oid, &live("manual")).unwrap(); // nothing is made yet: any change is fine
    kit.update_order_settings(&oid, &Settings::default()).unwrap();
    take(&kit, &oid, "trace-ops");
    post_task(&kit, &oid, "trace-ops");
    refused(kit.update_order_settings(&oid, &live("manual")),
            "already holds the work of a dry run. Place a new order for a live run");
    kit.update_order_settings(&oid, &Settings::from_value(&json!({"max_tries": 4}))).unwrap();
    assert_eq!(kit.order_settings(&oid).unwrap().max_tries, 4);
    assert!(!kit.order_settings(&oid).unwrap().live());
    let live_order = new_order(&kit);
    kit.update_order_settings(&live_order, &live("manual")).unwrap();
    kit.store.start_attempt(&Attempt::new(&live_order, "trace-ops", 1, 0, "checker", "")).unwrap();
    refused(kit.update_order_settings(&live_order, &Settings::default()), "work of a live run");
}

#[test]
fn test_a_newer_council_decision_than_the_one_shown_stops_the_signature() {
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let shown = kit.covers(&oid, "sign-tapeout").unwrap();
    let seen: IndexMap<String, i64> =
        shown.iter().map(|c| (c["task"].as_str().unwrap().to_string(), c["version"].as_i64().unwrap())).collect();
    let decided: IndexMap<String, i64> =
        shown.iter().map(|c| (c["task"].as_str().unwrap().to_string(), c["decisions"].as_i64().unwrap())).collect();
    let decision = json!({"question": "Q", "choice": "change something first", "argument": "a"});
    kit.apply_decision(&oid, "predict-lock", &decision).unwrap();
    refused(kit.sign(&oid, "sign-tapeout", "Ada", "", Some(&seen), Some(&decided)),
            "The council decided again about predict-lock");
    let decided: IndexMap<String, i64> = kit
        .covers(&oid, "sign-tapeout")
        .unwrap()
        .iter()
        .map(|c| (c["task"].as_str().unwrap().to_string(), c["decisions"].as_i64().unwrap()))
        .collect();
    kit.sign(&oid, "sign-tapeout", "Ada", "", Some(&seen), Some(&decided)).unwrap();
}

#[test]
fn test_resuming_an_order_parked_at_a_stage_limit_doubles_that_limit() {
    let kit = eng();
    let oid = new_order(&kit);
    let stage = stage_of(&kit, &oid, "trace-ops");
    put(&kit, &oid, "orders", &format!("stage-cap/{stage}"), json!(2.0), "factory");
    kit.add_spend(&oid, "trace-ops", 5.0, true).unwrap();
    kit.set_order_status(&oid, OrderStatus::Parked, "look").unwrap();
    kit.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    assert_eq!(kit.stage_money(&oid).unwrap()[stage.as_str()].cap, Some(8.0));
}

#[test]
fn test_a_run_that_starts_once_all_is_still_is_the_sitting_that_was_owed() {
    // predict-lock was stale anyway, because a number moved. Its council then sits once, not twice.
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let mut st = kit.state(&oid, "predict-lock").unwrap();
    st.stale = true;
    kit.store.save_state(&st).unwrap();
    kit.sit_again(&oid, "predict-lock").unwrap();
    take(&kit, &oid, "predict-lock");
    post_task(&kit, &oid, "predict-lock");
    let st = kit.state(&oid, "predict-lock").unwrap();
    assert!(st.status == Status::Done && !st.sit_owed);
}

#[test]
fn test_foundry_checksums_are_read_whatever_their_capitals() {
    let kit = eng();
    let oid = new_order(&kit);
    manual_foundry_at_gate(&kit, &oid);
    let signed = json!([{"task": "finish-gdsii", "name": "chip.GDS", "sha256": "ab".repeat(32)},
                        {"task": "finish-gdsii", "name": "notes.txt", "sha256": "cd".repeat(32)}]);
    let signature = json!({"signer": "Ada", "note": "", "signed_at": 0.0, "covers": {}, "files": signed});
    put(&kit, &oid, "orders", "sign-tapeout/signature", signature, "person");
    let shown = format!("chip.GDS  {}\nnotes.txt  {}", "AB".repeat(32), "CD".repeat(32));
    kit.foundry_result(&oid, "foundry-accept", true, "ok", Some(&shown), false).unwrap();
    assert_eq!(latest_value(&kit, &oid, "orders", "foundry-accept/accepted")["checksums"], "all equal the signed ones");
}

#[test]
fn test_waiting_label_is_the_signature_label_or_sign() {
    let kit = eng();
    let oid = new_order(&kit);
    drive_until(&kit, &oid, &["sign-access"], &[]);
    let label = |snap: &Value| {
        let row = snap["waiting"].as_array().unwrap().iter().find(|w| w["task"] == "sign-tapeout").unwrap();
        row["label"].clone()
    };
    assert_eq!(label(&kit.snapshot(&oid, 0).unwrap()), "Sign the tapeout");
    // a person task with no sign label is labelled Sign
    let mut d = kit.task_def(&oid, "sign-tapeout").unwrap();
    d.sign = None;
    kit.store.update_order_task(&oid, &d).unwrap();
    kit.forget_graph(&oid);
    assert_eq!(label(&kit.snapshot(&oid, 0).unwrap()), "Sign");
}

#[test]
fn test_order_spec_shows_progress_only_for_an_active_task() {
    let kit = eng();
    let oid = new_order(&kit);
    let mut st = kit.state(&oid, "trace-ops").unwrap();
    st.progress = Some(0.5);
    kit.store.save_state(&st).unwrap();
    let row = |spec: &Value| spec["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "trace-ops").unwrap().clone();
    let spec = kit.order_spec(&oid).unwrap();
    assert_eq!(row(&spec)["state"], "ready");
    assert!(row(&spec)["progress"].is_null());
    take(&kit, &oid, "trace-ops");
    let mut st = kit.state(&oid, "trace-ops").unwrap();
    st.progress = Some(0.25);
    kit.store.save_state(&st).unwrap();
    assert_eq!(row(&kit.order_spec(&oid).unwrap())["progress"], 0.25);
}

#[test]
fn test_covers_shows_the_newest_council_decision() {
    let kit = eng();
    let oid = new_order(&kit);
    kit.apply_decision(&oid, "define-evals", &json!({"question": "Q", "choice": "A", "argument": "x"})).unwrap();
    kit.apply_decision(&oid, "define-evals", &json!({"question": "Q2", "choice": "B", "argument": "y"})).unwrap();
    let covers = kit.covers(&oid, "set-targets").unwrap();
    let got = covers.iter().find(|c| c["task"] == "define-evals").unwrap();
    assert_eq!(got["decisions"], 2);
    assert_eq!(got["decision"]["question"], "Q2");
    assert_eq!(got["decision"]["choice"], "B");
}

#[test]
fn test_snapshot_shows_a_hold_while_the_service_is_away() {
    let kit = eng();
    let oid = new_order(&kit);
    assert!(kit.snapshot(&oid, 0).unwrap()["hold"].is_null());
    take(&kit, &oid, "trace-ops");
    let retry = factory_core::util::now() + 600.0;
    kit.hold(&oid, "trace-ops", "loop-01", "The agent is away.", Some(retry)).unwrap();
    let hold = kit.snapshot(&oid, 0).unwrap()["hold"].clone();
    assert_eq!(hold["reason"], "The agent is away.");
    assert!(hold["until"].as_f64().unwrap() >= retry);
}

#[test]
fn a_task_that_another_program_added_is_seen_at_the_next_refresh() {
    let kit = eng();
    let oid = new_order(&kit);
    kit.refresh(&oid).unwrap();
    assert!(!kit.graph(&oid).unwrap().tasks.contains_key("lab-late"));

    let other = factory_core::store::Store::open(&kit.dir.path().join("f.sqlite")).unwrap();
    let mut lab = kit.task_def(&oid, "trace-ops").unwrap();
    lab.id = "lab-late".into();
    other.add_order_task(&oid, &lab).unwrap();
    other.save_state(&factory_core::contracts::TaskState::new(&oid, "lab-late")).unwrap();

    kit.refresh(&oid).unwrap();
    assert!(kit.graph(&oid).unwrap().tasks.contains_key("lab-late"));
    assert_eq!(kit.state(&oid, "lab-late").unwrap().status, kit.state(&oid, "trace-ops").unwrap().status);
}
