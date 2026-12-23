//! Tests that a rule's removal would fail: the sealing tests of tests/test_engine.py (lines 1226 to 1260 and 1416 to 1480),
//! and one test for each rule that the mutation checks found nothing for (post, inputs, rulers, stash).

use crate::stash::{Copied, SealSplit, split};
use crate::testkit::*;
use crate::{Engine, Tools};
use factory_core::contracts::{Settings, Status, TaskDef};
use factory_core::store::Put;
use factory_core::{Error, py};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

fn ints(n: i64) -> Value {
    Value::Array((0..n).map(|i| json!(i)).collect())
}

/// Ten prompts that are long enough to be recognised as sealed texts.
fn prompts() -> Value {
    Value::Array((0..10).map(|i| json!(format!("Prompt number {i:02}: tell me something about chips"))).collect())
}

fn write_json(dir: &Path, name: &str, items: &Value) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(name), py::dumps(items)).unwrap();
}

/// An engine that splits sealed items with a fixed draw, so a test knows which items will be hidden.
fn pinned(kit: &Kit, seed: u64) -> Engine {
    let bp = kit.blueprint.clone();
    let mut eng = Engine::new(kit.store.clone(), bp.clone(), &kit.runs_dir, Some(Settings::default()),
                              Arc::new(FakeTools(bp)) as Arc<dyn Tools>).unwrap();
    eng.draw = Box::new(move |_| seed);
    eng
}

/// Claims the sealing task and posts a sealing answer for items.json in `approach`, plus `extra`.
fn seal_post(eng: &Engine, oid: &str, approach: &Path, extra: Value) -> factory_core::Result<()> {
    take(eng, oid, "seal-tests");
    let mut ans = json!({"summary": "sealed", "numbers": [], "artifacts": [], "library": [], "requests": [],
                         "tools": [], "journal": [], "decision_needed": null,
                         "seal": [{"file": "items.json", "hidden_share": 0.5}]});
    for (k, v) in extra.as_object().into_iter().flatten() {
        ans[k] = v.clone();
    }
    eng.post(oid, "seal-tests", "loop-01", None, &ans, &IndexMap::new(), Some(approach), false)
}

/// Claims until `tid` is on the loop's lease, posting the other tasks on the way (they need their own inputs first).
fn reach(eng: &Engine, oid: &str, tid: &str, loop_id: &str) {
    for _ in 0..500 {
        match eng.claim(oid, loop_id).unwrap() {
            Some(got) if got == tid => return,
            Some(got) => post_task(eng, oid, &got),
            None => {
                // a task this loop claimed earlier is still on its lease: post it first
                let held: Option<String> = eng.graph(oid).unwrap().tasks.keys()
                    .find(|t| t.as_str() != tid && eng.state(oid, t).unwrap().lease.as_deref() == Some(loop_id))
                    .cloned();
                if let Some(other) = held {
                    post_task(eng, oid, &other);
                    continue;
                }
                // nothing is ready: a person signs what waits for one
                let waiting: Vec<String> = eng.snapshot(oid, 0).unwrap()["waiting"].as_array().unwrap().iter()
                    .filter(|w| w["kind"] == "sign")
                    .map(|w| w["task"].as_str().unwrap().to_string())
                    .collect();
                assert!(!waiting.is_empty(), "{tid} never became ready");
                for person in waiting {
                    eng.sign(oid, &person, "tester", "", None, None).unwrap();
                }
            }
        }
    }
    panic!("could not reach {tid}");
}

/// Takes the task on this loop, unless the loop already holds it from an earlier claim.
fn lease_for(eng: &Engine, oid: &str, tid: &str, loop_id: &str) {
    if eng.state(oid, tid).unwrap().lease.as_deref() != Some(loop_id) {
        take_as(eng, oid, tid, loop_id);
    }
}

fn kept_names(eng: &Engine, oid: &str, page: &str, key: &str) -> Vec<String> {
    let e = eng.store.latest(oid, page, key).unwrap().unwrap();
    e.value["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect()
}

fn hidden_of(eng: &Engine, oid: &str, task: &str, stem: &str) -> Value {
    eng.store.latest_with_hidden(oid, "tests", &format!("{task}/sealed/{stem}")).unwrap().unwrap().value
}

fn seal_def(eng: &Engine, oid: &str) -> TaskDef {
    eng.task_def(oid, "seal-tests").unwrap()
}

fn hidden_count(eng: &Engine, oid: &str) -> usize {
    eng.sealed_items(oid).unwrap()[0]["items"].as_array().unwrap().len()
}

// ───────────────────────── sealing, as the Python tests had it ─────────────────────────

#[test]
fn test_sealing_splits_items_keeps_the_open_part_as_an_artifact_and_hides_the_rest() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &ints(10));
    let eng = pinned(&kit, 7);
    seal_post(&eng, &oid, &app, json!({})).unwrap();
    let sealed = eng.sealed_items(&oid).unwrap();
    assert_eq!((&sealed[0]["task"], &sealed[0]["name"], sealed[0]["items"].as_array().unwrap().len()),
               (&json!("seal-tests"), &json!("items"), 5));
    assert_eq!(kept_names(&eng, &oid, "tests", "seal-tests/artifacts"), ["sealed-open-items.json"]);
    let hidden = eng.store.latest_with_hidden(&oid, "tests", "seal-tests/sealed/items").unwrap().unwrap();
    assert!(hidden.hidden && hidden.value["count"] == json!(10));
    assert!(eng.store.latest(&oid, "tests", "seal-tests/sealed/items").unwrap().is_none());
    assert_eq!(eng.state(&oid, "seal-tests").unwrap().result_version, 1);
    // the same split is reused, so nothing moves
    let info: SealSplit = eng.seal_items(&oid, &seal_def(&eng, &oid), "items.json", Some(&json!(0.5)), Some(&app)).unwrap();
    assert_eq!(json!(info.seed), hidden.value["seed"]);
    assert_eq!(info.items.len(), 5);
    assert!(info.items.iter().all(|x| x.as_i64().is_some_and(|n| (0..10).contains(&n))));
}

#[test]
fn test_a_task_that_seals_items_cannot_post_without_sealing_any() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &ints(1));
    let err = seal_post(&kit, &oid, &app, json!({"artifacts": ["items.json"]})).unwrap_err();
    assert!(err.to_string().contains("could not be sealed: items.json must be a JSON list of at least 2 items"));
    let plain = answer(&kit, &oid, "seal-tests", json!(1), json!({}));
    let err = kit.post(&oid, "seal-tests", "loop-01", None, &plain, &IndexMap::new(), Some(&app), false).unwrap_err();
    assert!(err.to_string().contains("seals no test items"));
    assert!(kit.sealed_items(&oid).unwrap().is_empty());
    assert_eq!(kit.state(&oid, "seal-tests").unwrap().result_version, 0);
    assert!(files_under(&kit.runs_dir.join(&oid)).is_empty());
}

#[test]
fn test_sealing_refuses_the_whole_items_file_as_an_artifact() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &ints(4));
    seal_post(&kit, &oid, &app, json!({"artifacts": ["items.json"]})).unwrap();
    assert!(said(&kit, &oid, "seal-tests listed items.json, which holds sealed items. It was not kept."));
    assert_eq!(kept_names(&kit, &oid, "tests", "seal-tests/artifacts"), ["sealed-open-items.json"]);
}

#[test]
fn test_no_other_file_of_the_post_may_carry_a_sealed_item_out() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    let items = prompts();
    write_json(&app, "items.json", &items);
    std::fs::copy(app.join("items.json"), app.join("copy.json")).unwrap();
    let texts: Vec<String> = items.as_array().unwrap().iter().filter_map(|v| v.as_str().map(String::from)).collect();
    let report = format!("All prompts:\n{}", texts.join("\n"));
    std::fs::write(app.join("report.md"), report).unwrap();
    std::fs::write(app.join("notes.md"), "Ten prompts, none quoted here.").unwrap();
    let eng = pinned(&kit, 7);
    seal_post(&eng, &oid, &app, json!({"artifacts": ["copy.json", "report.md", "notes.md"]})).unwrap();
    let mut names = kept_names(&eng, &oid, "tests", "seal-tests/artifacts");
    names.sort();
    assert_eq!(names, ["notes.md", "sealed-open-items.json"]);
    let hidden = eng.sealed_items(&oid).unwrap()[0]["items"].clone();
    for p in files_under(&eng.runs_dir.join(&oid).join("pages")) {
        let bytes = std::fs::read(&p).unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        for h in hidden.as_array().unwrap() {
            let plain = h.as_str().unwrap();
            let escaped = py::dumps(h);
            assert!(!text.contains(plain) && !text.contains(&escaped[1..escaped.len() - 1]), "{}", p.display());
        }
    }
}

#[test]
fn test_a_hidden_item_outside_the_items_file_refuses_the_whole_sealing_post() {
    let items = prompts();
    let hidden: Vec<Value> = split(items.as_array().unwrap(), 7, 0.5).1;
    let cases = [
        ("number", json!({"numbers": [{"name": "count", "value": hidden[0]}]})),
        ("note", json!({"numbers": [{"name": "count", "value": 10, "note": format!("Seen: {}", hidden[1].as_str().unwrap())}]})),
        ("journal", json!({"journal": [{"finding": format!("The prompt {} failed.", hidden[2].as_str().unwrap()),
                                         "rerun": null}]})),
    ];
    for (where_, extra) in cases {
        let kit = eng();
        let oid = new_order(&kit);
        let app = kit.dir.path().join("app");
        write_json(&app, "items.json", &items);
        let eng = pinned(&kit, 7);
        let err = seal_post(&eng, &oid, &app, extra).unwrap_err();
        assert!(err.to_string().contains("holds a sealed item outside the items file"), "{where_}: {err}");
        assert!(eng.sealed_items(&oid).unwrap().is_empty());
        assert_eq!(eng.state(&oid, "seal-tests").unwrap().result_version, 0);
    }
}

#[test]
fn test_an_open_item_and_counts_may_appear_in_a_sealing_answer() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &prompts());
    let open: Vec<Value> = split(prompts().as_array().unwrap(), 7, 0.5).0;
    let eng = pinned(&kit, 7);
    let summary = format!("Shown to makers: {}", open[0].as_str().unwrap());
    let extra = json!({"summary": summary, "numbers": [{"name": "count", "value": 10, "note": "ten in all"}]});
    seal_post(&eng, &oid, &app, extra).unwrap();
    assert_eq!(eng.state(&oid, "seal-tests").unwrap().result_version, 1);
    assert_eq!(hidden_count(&eng, &oid), 5);
}

// ───────────────────────── stash: what the sealing reads and refuses ─────────────────────────

#[test]
fn test_a_byte_order_mark_is_skipped() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(py::dumps(&ints(10)).into_bytes());
    std::fs::write(app.join("items.json"), bytes).unwrap();
    seal_post(&kit, &oid, &app, json!({})).unwrap();
    assert_eq!(hidden_count(&kit, &oid), 5);
}

#[test]
fn test_a_whole_number_wider_than_64_bits_refuses_the_sealing() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    // 2^70 as text, and a string that holds digits (the string must not count)
    std::fs::write(app.join("items.json"), r#"["a 1180591620717411303424 b", 1180591620717411303424, 2]"#).unwrap();
    let err = seal_post(&kit, &oid, &app, json!({})).unwrap_err();
    assert!(err.to_string().contains("items.json holds a whole number of more than 64 bits. Write it as a text."));
    assert!(kit.sealed_items(&oid).unwrap().is_empty());
}

#[test]
fn test_share_text_is_read_like_pythons_float() {
    // float("0_8") is 8.0 and is clamped to 0.9; "0.8_5" is 0.85; a double underscore or a letter is no number
    for (share, want) in [("0_8", 9), ("0.8_5", 9), (" 0.8 ", 8), ("0__8", 5), ("0.8x", 5)] {
        let kit = eng();
        let oid = new_order(&kit);
        let app = kit.dir.path().join("app");
        write_json(&app, "items.json", &ints(10));
        let eng = pinned(&kit, 7);
        let extra = json!({"seal": [{"file": "items.json", "hidden_share": share}]});
        seal_post(&eng, &oid, &app, extra).unwrap();
        assert_eq!(hidden_count(&eng, &oid), want, "share {share:?}");
    }
}

#[test]
fn test_a_tiny_or_large_share_still_leaves_one_item_each_side() {
    for (n, share, hidden) in [(2, 0.1, 1), (2, 0.9, 1)] {
        let kit = eng();
        let oid = new_order(&kit);
        let app = kit.dir.path().join("app");
        write_json(&app, "items.json", &ints(n));
        seal_post(&kit, &oid, &app, json!({"seal": [{"file": "items.json", "hidden_share": share}]})).unwrap();
        assert_eq!(hidden_count(&kit, &oid), hidden, "n {n} share {share}");
        let open = kit.store.latest(&oid, "tests", "seal-tests/artifacts").unwrap().unwrap();
        assert_eq!(open.value["files"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn test_a_tiny_share_is_clamped_to_a_tenth() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &ints(100));
    seal_post(&kit, &oid, &app, json!({"seal": [{"file": "items.json", "hidden_share": 0.02}]})).unwrap();
    assert_eq!(hidden_count(&kit, &oid), 10);
}

#[test]
fn test_a_copy_of_a_short_items_file_is_refused_too() {
    // short items are too common to be recognised in a copy, so only the whole file's bytes give the copy away
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &json!(["one", "two", "three"]));
    std::fs::copy(app.join("items.json"), app.join("copy.json")).unwrap();
    seal_post(&kit, &oid, &app, json!({"artifacts": ["copy.json"]})).unwrap();
    assert!(said(&kit, &oid, "seal-tests listed copy.json, which holds sealed items. It was not kept."));
    assert_eq!(kept_names(&kit, &oid, "tests", "seal-tests/artifacts"), ["sealed-open-items.json"]);
}

#[test]
fn test_two_artifacts_with_one_copy_are_both_refused() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &prompts());
    let hidden = split(prompts().as_array().unwrap(), 7, 0.5).1;
    let leak = hidden[0].as_str().unwrap().to_string();
    for folder in ["x", "y"] {
        std::fs::create_dir_all(app.join(folder)).unwrap();
        std::fs::write(app.join(folder).join("leak.txt"), &leak).unwrap();
    }
    let eng = pinned(&kit, 7);
    seal_post(&eng, &oid, &app, json!({"artifacts": ["x/leak.txt", "y/leak.txt"]})).unwrap();
    assert!(said(&eng, &oid, "seal-tests listed x/leak.txt, which holds sealed items. It was not kept."));
    assert!(said(&eng, &oid, "seal-tests listed y/leak.txt, which holds sealed items. It was not kept."));
    assert_eq!(kept_names(&eng, &oid, "tests", "seal-tests/artifacts"), ["sealed-open-items.json"]);
}

#[test]
fn test_a_name_with_a_space_is_refused_for_sealing() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "my items.json", &ints(4));
    take(&kit, &oid, "seal-tests");
    let ans = json!({"summary": "s", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [],
                     "journal": [], "decision_needed": null, "seal": [{"file": "my items.json"}]});
    let err = kit.post(&oid, "seal-tests", "loop-01", None, &ans, &IndexMap::new(), Some(&app), false).unwrap_err();
    assert!(err.to_string().contains("my items.json has a name that is not allowed."));
}

#[test]
fn test_a_list_of_one_item_is_refused() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &ints(1));
    let err = seal_post(&kit, &oid, &app, json!({})).unwrap_err();
    assert!(matches!(err, Error::Invalid(_)));
    assert!(err.to_string().contains("items.json must be a JSON list of at least 2 items."));
}

#[test]
fn test_a_reseal_keeps_the_seed_only_for_the_same_items() {
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    write_json(&app, "items.json", &prompts());
    seal_post(&pinned(&kit, 7), &oid, &app, json!({})).unwrap();
    let d = seal_def(&kit, &oid);
    let same = pinned(&kit, 9).seal_items(&oid, &d, "items.json", Some(&json!(0.5)), Some(&app)).unwrap();
    assert_eq!(same.seed, 7, "the same items keep the seed");
    let other: Vec<Value> = (0..10).map(|i| json!(format!("Other prompt {i:02}: a different question here"))).collect();
    write_json(&app, "items.json", &Value::Array(other));
    let changed = pinned(&kit, 9).seal_items(&oid, &d, "items.json", Some(&json!(0.5)), Some(&app)).unwrap();
    assert_eq!(changed.seed, 9, "other items get the new draw");
}

// ───────────────────────── post: what a rule protects ─────────────────────────

fn messages_with(eng: &Engine, oid: &str, start: &str) -> usize {
    messages(eng, oid).iter().filter(|m| m.starts_with(start)).count()
}

#[test]
fn test_a_downstream_move_is_said_once() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({}));
    reach(&eng, &oid, "profile-ranges", "loop-01");
    post_with(&eng, &oid, "profile-ranges", "loop-01", json!(7), json!({}));
    for value in [2, 3] {
        eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "reopen": ["trace-ops"]})).unwrap();
        take(&eng, &oid, "trace-ops");
        post_with(&eng, &oid, "trace-ops", "loop-01", json!(value), json!({}));
    }
    // the second move finds profile-ranges stale already: no second line
    assert_eq!(messages_with(&eng, &oid, "trace-ops moved. profile-ranges"), 1);
    assert!(eng.state(&oid, "profile-ranges").unwrap().stale);
}

#[test]
fn test_a_restart_that_came_during_a_run_stales_the_post() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({}));
    reach(&eng, &oid, "profile-ranges", "loop-01"); // running, read trace-ops at version 1
    eng.apply_council(&oid, "trace-ops", &json!({"choice": "more budget", "reopen": ["trace-ops"]})).unwrap();
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(2), json!({})); // the run is restarted
    assert!(eng.state(&oid, "profile-ranges").unwrap().restart);
    // the run's answer is for the numbers as they are now, so the input check alone would call it fresh
    let mut used = eng.state(&oid, "profile-ranges").unwrap().claim_inputs;
    used.insert("trace-ops".into(), 2);
    let ans = answer(&eng, &oid, "profile-ranges", json!(7), json!({}));
    eng.post(&oid, "profile-ranges", "loop-01", None, &ans, &used, None, false).unwrap();
    let st = eng.state(&oid, "profile-ranges").unwrap();
    assert!(st.stale, "a restart that came during the run stales the post");
    assert_ne!(st.status, Status::Done);
}

#[test]
fn test_a_successful_post_clears_the_hold_doubling() {
    let eng = eng();
    let oid = new_order(&eng);
    let until_in = |eng: &Engine| eng.holding(&oid).unwrap()["until"].as_f64().unwrap() - factory_core::util::now();
    take(&eng, &oid, "trace-ops");
    let reason = "The model service is out of quota.";
    eng.hold(&oid, "trace-ops", "loop-01", reason, None).unwrap();
    assert!((until_in(&eng) - 60.0).abs() <= 5.0);
    eng.clear_hold(&oid).unwrap();
    assert_eq!(eng.claim(&oid, "loop-02").unwrap().as_deref(), Some("trace-ops"));
    eng.hold(&oid, "trace-ops", "loop-02", reason, None).unwrap();
    assert!((until_in(&eng) - 120.0).abs() <= 5.0, "a hold that follows another doubles");
    eng.clear_hold(&oid).unwrap();
    take_as(&eng, &oid, "trace-ops", "loop-03");
    post_with(&eng, &oid, "trace-ops", "loop-03", json!(1), json!({}));
    let next = eng.claim(&oid, "loop-04").unwrap().unwrap();
    eng.hold(&oid, &next, "loop-04", reason, None).unwrap();
    assert!((until_in(&eng) - 60.0).abs() <= 5.0, "a post clears the doubling");
}

#[test]
fn test_a_number_that_checks_itself_makes_no_rung_gap() {
    let kit = eng();
    let oid = new_order(&kit);
    // an earlier value on the orders page, at a lower rung, sits under the same key
    let earlier = Put { rung: Some("guess"), ..Put::by("define-evals") };
    kit.store.put_entry(&oid, "orders", "define-evals/x", &json!(1), earlier).unwrap();
    lease_for(&kit, &oid, "define-evals", "loop-01");
    let numbers = json!([{"name": "x", "value": 12, "rung": "model", "checks": "define-evals/x"}]);
    post_with(&kit, &oid, "define-evals", "loop-01", json!(1), json!({"numbers": numbers}));
    assert!(kit.store.latest_with_hidden(&oid, "tests", "rung-gap/define-evals.x").unwrap().is_none());
    assert!(kit.rung_gaps(&oid).unwrap().is_empty());
}

#[test]
fn test_a_number_that_is_not_written_again_is_not_checked_against_its_band_again() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({"numbers": [{"name": "x", "value": 1, "band": [0, 2]}]}));
    lease_for(&eng, &oid, "define-evals", "loop-01");
    let check = json!([{"name": "y", "value": 5, "checks": "trace-ops/x"}]);
    post_with(&eng, &oid, "define-evals", "loop-01", json!(1), json!({"numbers": check}));
    let line = "define-evals measured trace-ops/x outside its band. trace-ops runs again.";
    assert!(said(&eng, &oid, line));
    // trace-ops is posted again, then define-evals posts the same number again: nothing new is measured
    take_as(&eng, &oid, "trace-ops", "loop-02");
    post_with(&eng, &oid, "trace-ops", "loop-02", json!(1), json!({"numbers": [{"name": "x", "value": 1, "band": [0, 2]}]}));
    eng.apply_council(&oid, "define-evals", &json!({"choice": "more budget", "reopen": ["define-evals"]})).unwrap();
    take_as(&eng, &oid, "define-evals", "loop-03");
    post_with(&eng, &oid, "define-evals", "loop-03", json!(1), json!({"numbers": check}));
    assert_eq!(messages(&eng, &oid).iter().filter(|m| m.as_str() == line).count(), 1);
}

#[test]
fn test_equal_rungs_make_no_rung_gap() {
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({"numbers": [{"name": "x", "value": 10, "rung": "model"}]}));
    lease_for(&eng, &oid, "define-evals", "loop-01");
    let check = json!([{"name": "x", "value": 12, "rung": "model", "checks": "trace-ops/x"}]);
    post_with(&eng, &oid, "define-evals", "loop-01", json!(1), json!({"numbers": check}));
    assert!(eng.store.latest_with_hidden(&oid, "tests", "rung-gap/define-evals.x").unwrap().is_none());
    assert!(eng.rung_gaps(&oid).unwrap().is_empty());
}

// ───────────────────────── inputs ─────────────────────────

#[test]
fn test_a_task_reads_the_library() {
    let eng = eng();
    let oid = new_order(&eng);
    eng.store.put_entry(&oid, "library", "blk", &json!({"description": "a block"}), Put::by("trace-ops")).unwrap();
    let info = eng.inputs_for(&oid, "pad-ring").unwrap();
    assert!(info.entries.iter().any(|e| e.page == "library" && e.key == "blk"));
}

#[test]
fn test_every_task_reads_the_order_form() {
    let eng = eng();
    let oid = new_order(&eng);
    let info = eng.inputs_for(&oid, "trace-ops").unwrap();
    assert!(info.entries.iter().any(|e| e.page == "orders" && e.key == "order/form"));
}

#[test]
fn test_a_lab_task_reads_the_200_latest_findings() {
    let eng = eng();
    let oid = new_order(&eng);
    for i in 0..205 {
        eng.journal(&oid, "trace-ops", &format!("finding number {i}"), "finding").unwrap();
    }
    let info = eng.inputs_for(&oid, "lab-kv").unwrap();
    assert_eq!(info.entries.iter().filter(|e| e.page == "journal").count(), 200);
}

// ───────────────────────── rulers and the computer ─────────────────────────

#[test]
fn test_a_tool_change_leaves_an_unposted_task_unmarked() {
    let eng = eng();
    let oid = new_order(&eng);
    let out = eng.stale_on_tool_change(&oid, None, None).unwrap();
    assert!(out.is_empty());
    assert!(!eng.state(&oid, "flow-check").unwrap().stale);
}

#[test]
fn test_an_unchanged_computer_logs_nothing() {
    let eng = eng();
    let oid = new_order(&eng);
    let versions = json!({"python": "3.12", "pdk": "1.0"});
    assert!(eng.check_machine(&oid, &versions).unwrap().is_empty());
    let before = messages(&eng, &oid).len();
    assert!(eng.check_machine(&oid, &versions).unwrap().is_empty());
    assert_eq!(messages(&eng, &oid).len(), before);
    assert!(!messages(&eng, &oid).iter().any(|m| m.starts_with("This computer changed")));
}

#[test]
fn test_the_task_that_changes_a_ruler_is_not_among_those_tested() {
    let kit = eng();
    let eng = &kit.eng;
    let oid = new_order(eng);
    let src = kit.dir.path().join("check_trace.py");
    std::fs::write(&src, "print('{}')\n").unwrap();
    assert!(eng.register_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Checks the trace.").unwrap());
    // work until freeze-spec has posted; the persons on the way are signed
    for _ in 0..60 {
        work(eng, &oid, &[]);
        if eng.state(&oid, "freeze-spec").unwrap().result_version >= 1 {
            break;
        }
        let snap = eng.snapshot(&oid, 0).unwrap();
        let waiting: Vec<String> = snap["waiting"].as_array().unwrap().iter()
            .filter(|w| w["kind"] == "sign")
            .map(|w| w["task"].as_str().unwrap().to_string())
            .collect();
        for tid in waiting {
            eng.sign(&oid, &tid, "tester", "", None, None).unwrap();
        }
    }
    assert!(eng.state(&oid, "freeze-spec").unwrap().result_version >= 1, "freeze-spec never posted");
    assert!(eng.change_ruler(&oid, "freeze-spec", "trace-requirements", &src, "Stricter.", &json!({"id": 7, "reopen": []})).unwrap());
    let event = eng.store.events(&oid, 0, i64::MAX, false).unwrap().into_iter()
        .find(|e| e.kind == "tool" && e.message.starts_with("The council accepted"))
        .unwrap();
    let tested: Vec<&str> = event.data["tested"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!tested.contains(&"freeze-spec"));
}


#[test]
fn test_the_items_file_leaves_no_copy_in_the_order_folder() {
    // the items file is refused by its name and its bytes: no stored copy of it may stay in the order's folder
    let kit = eng();
    let oid = new_order(&kit);
    let app = kit.dir.path().join("app");
    let items = ints(4);
    write_json(&app, "items.json", &items);
    let bytes = py::dumps(&items).into_bytes();
    seal_post(&kit, &oid, &app, json!({"artifacts": ["items.json"]})).unwrap();
    assert!(said(&kit, &oid, "seal-tests listed items.json, which holds sealed items. It was not kept."));
    for p in files_under(&kit.runs_dir.join(&oid)) {
        let found = std::fs::read(&p).unwrap();
        assert!(found != bytes, "a copy of the items file stayed at {}", p.display());
    }
}

#[test]
fn test_a_task_that_reads_its_own_earlier_write_is_not_moved_by_it() {
    // the task's own write after its last post is not a move under its rerun context
    let eng = eng();
    let oid = new_order(&eng);
    take(&eng, &oid, "trace-ops");
    post_with(&eng, &oid, "trace-ops", "loop-01", json!(1), json!({}));
    let own = Put { author: "trace-ops", ..Default::default() };
    eng.store.put_entry(&oid, "orders", "trace-ops/own", &json!(1), own).unwrap();
    let read = json!({"page": "orders", "key": "trace-ops/own", "version": 1});
    let summary = Put { author: "trace-ops", inputs: std::slice::from_ref(&read), ..Default::default() };
    eng.store.put_entry(&oid, "orders", "trace-ops/summary", &json!("made"), summary).unwrap();
    let own = Put { author: "trace-ops", ..Default::default() };
    eng.store.put_entry(&oid, "orders", "trace-ops/own", &json!(2), own).unwrap();
    let ctx = eng.rerun_context(&oid, "trace-ops").unwrap().unwrap();
    let moved = ctx["moved"].as_array().unwrap();
    assert!(!moved.iter().any(|m| m["key"] == "trace-ops/own"), "{moved:?}");
}
