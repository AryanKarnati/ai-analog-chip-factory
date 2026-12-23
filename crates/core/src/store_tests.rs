//! Tests for store.rs (DESIGN.md §3.2). No network, no model calls.

use super::*;
use crate::contracts::{Attempt, Event, OrderStatus, Status, Step, TaskDef, TaskState};
use indexmap::IndexMap;
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

fn make_task(tid: &str) -> TaskDef {
    TaskDef {
        id: tid.into(),
        name: format!("Task {tid}"),
        stage: "s".into(),
        lane: "l".into(),
        flow: (0, 1),
        kind: "make".into(),
        ..Default::default()
    }
}

/// A store in a fresh folder. Keep the TempDir alive as long as the store is used.
fn fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("a temp folder");
    let store = Store::open(&dir.path().join("sub").join("factory.sqlite")).expect("a store");
    (dir, store)
}

fn new_order(store: &Store, oid: &str, tasks: Option<Vec<TaskDef>>) -> String {
    let tasks = tasks.unwrap_or_else(|| vec![make_task("a"), TaskDef { needs: vec!["a".into()], ..make_task("b") }]);
    store.create_order(oid, "Order one", &json!({"spec": 1}), &json!({"pool_size": 3}), &tasks).expect("an order");
    oid.to_string()
}

fn ids<T>(items: &[T], id: impl Fn(&T) -> String) -> Vec<String> {
    items.iter().map(id).collect()
}

// ───────────────────────── orders ─────────────────────────

#[test]
fn test_order_create_get_update() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let o = store.get_order("o1").unwrap().unwrap();
    assert_eq!(o.id, "o1");
    assert_eq!(o.name, "Order one");
    assert_eq!(o.status, OrderStatus::Running);
    assert_eq!(o.form, json!({"spec": 1}));
    assert_eq!(o.settings, json!({"pool_size": 3}));
    assert_eq!(o.finished_at, None);
    assert!(store.get_order("missing").unwrap().is_none());

    store
        .update_order(
            "o1",
            OrderUpdate {
                status: Some(OrderStatus::Paused),
                note: Some("waiting".into()),
                settings: Some(json!({"pool_size": 5})),
                ..Default::default()
            },
        )
        .unwrap();
    store.update_order("o1", OrderUpdate { finished_at: Some(Some(123.5)), ..Default::default() }).unwrap();
    let o = store.get_order("o1").unwrap().unwrap();
    assert_eq!(
        (o.status, o.note.as_deref(), o.settings, o.finished_at),
        (OrderStatus::Paused, Some("waiting"), json!({"pool_size": 5}), Some(123.5))
    );

    // a person changes the order (DESIGN 5.5 D)
    store
        .update_order("o1", OrderUpdate { name: Some("Renamed".into()), form: Some(json!({"spec": 2})), ..Default::default() })
        .unwrap();
    let o = store.get_order("o1").unwrap().unwrap();
    assert_eq!((o.name.as_str(), o.form), ("Renamed", json!({"spec": 2})));
    assert!(matches!(store.update_order("missing", OrderUpdate { note: Some("x".into()), ..Default::default() }),
        Err(Error::NotFound(_))));
}

#[test]
fn test_list_orders_newest_first_and_next_number() {
    let (_dir, store) = fixture();
    assert_eq!(store.next_order_number().unwrap(), 1);
    new_order(&store, "first", None);
    new_order(&store, "second", None);
    new_order(&store, "third", None);
    assert_eq!(ids(&store.list_orders().unwrap(), |o| o.id.clone()), ["third", "second", "first"]);
    assert_eq!(store.next_order_number().unwrap(), 4);
}

#[test]
fn test_duplicate_order_rolls_back() {
    let (_dir, store) = fixture();
    new_order(&store, "dup", Some(vec![make_task("a")]));
    assert!(store.create_order("dup", "x", &json!({}), &json!({}), &[make_task("x"), make_task("y")]).is_err());
    assert_eq!(ids(&store.order_tasks("dup").unwrap(), |t| t.id.clone()), ["a"]);
}

// ───────────────────────── order tasks ─────────────────────────

#[test]
fn test_order_tasks_in_seq_order_and_add_dynamic() {
    let (_dir, store) = fixture();
    let tasks = vec![
        make_task("c"),
        TaskDef { needs: vec!["c".into()], ..make_task("a") },
        TaskDef { uses: vec!["a".into()], flow: (2, 3), ..make_task("b") },
    ];
    new_order(&store, "o1", Some(tasks));
    let got = store.order_tasks("o1").unwrap();
    assert_eq!(ids(&got, |t| t.id.clone()), ["c", "a", "b"]);
    assert_eq!(got[1].needs, ["c"]);
    assert_eq!(got[2].uses, ["a"]);
    assert_eq!(got[2].flow, (2, 3));
    assert!(got.iter().all(|t| !t.dynamic));

    store.add_order_task("o1", &TaskDef { kind: "lab".into(), dynamic: true, ..make_task("lab-1") }).unwrap();
    store.add_order_task("o1", &TaskDef { kind: "lab".into(), dynamic: true, ..make_task("lab-2") }).unwrap();
    let got = store.order_tasks("o1").unwrap();
    assert_eq!(ids(&got, |t| t.id.clone()), ["c", "a", "b", "lab-1", "lab-2"]);
    assert!(got[3].dynamic);
}

#[test]
fn test_update_order_task_changes_only_the_order_copy() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", Some(vec![make_task("a")]));
    store.update_order_task("o1", &TaskDef { name: "Renamed".into(), ..make_task("a") }).unwrap();
    assert_eq!(store.order_tasks("o1").unwrap()[0].name, "Renamed");
    assert!(matches!(store.update_order_task("o1", &make_task("nope")), Err(Error::NotFound(_))));
}

// ───────────────────────── task states ─────────────────────────

#[test]
fn test_state_round_trip_keeps_enums() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let st = TaskState {
        status: Status::Active,
        step: Step::Make,
        tries: 2,
        progress: Some(0.4),
        lease: Some("loop-3".into()),
        lease_expires: Some(1000.0),
        inputs: IndexMap::from([("x".to_string(), 2)]),
        extra_uses: vec!["lab-1".into()],
        note: "making it".into(),
        ..TaskState::new("o1", "a")
    };
    store.save_state(&st).unwrap();
    let got = store.get_state("o1", "a").unwrap();
    assert_eq!(got.status, Status::Active);
    assert_eq!(got.step, Step::Make);
    assert_eq!(got.tries, 2);
    assert_eq!(got.progress, Some(0.4));
    assert_eq!(got.inputs.get("x"), Some(&2));
    assert_eq!(got.inputs.len(), 1);
    assert_eq!(got.extra_uses, ["lab-1"]);
    assert!(got.updated_at > 0.0);

    store.save_state(&TaskState::new("o1", "b")).unwrap();
    let states = store.list_states("o1").unwrap();
    assert_eq!(ids(&states, |s| s.task_id.clone()), ["a", "b"]);
    assert_eq!(states[1].status, Status::Blocked);
    assert_eq!(states[1].step, Step::Locked);

    assert!(matches!(store.get_state("o1", "nope"), Err(Error::NotFound(_))));
}

// ───────────────────────── entries (pages) ─────────────────────────

#[test]
fn test_put_entry_versions() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let put = Put { rung: Some("model"), unit: Some("tok/s"), ..Put::by("a") };
    let (e1, new1) = store.put_entry("o1", "orders", "a/tokens", &json!(10), put.clone()).unwrap();
    assert!(new1 && e1.version == 1 && e1.value == json!(10));

    let (same, new2) = store.put_entry("o1", "orders", "a/tokens", &json!(10), put).unwrap();
    assert!(!new2);
    assert_eq!(same.version, 1);
    assert_eq!(store.history("o1", "orders", "a/tokens", false).unwrap().len(), 1);

    let inputs = [json!({"page": "orders", "key": "x", "version": 1})];
    let (e2, new3) = store.put_entry("o1", "orders", "a/tokens", &json!(12), Put { inputs: &inputs, ..Put::by("a") }).unwrap();
    assert!(new3 && e2.version == 2);
    assert_eq!(e2.inputs, inputs);

    let hist = store.history("o1", "orders", "a/tokens", false).unwrap();
    assert_eq!(hist.iter().map(|h| h.version).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(hist.iter().map(|h| h.value.clone()).collect::<Vec<_>>(), [json!(10), json!(12)]);
    assert_eq!(store.latest("o1", "orders", "a/tokens").unwrap().unwrap().version, 2);
    assert!(store.latest("o1", "orders", "none").unwrap().is_none());
}

#[test]
fn test_same_value_at_a_higher_rung_is_a_new_version() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let model = Put { rung: Some("model"), unit: Some("dB"), ..Put::by("a") };
    store.put_entry("o1", "orders", "a/gain", &json!(4.2), model).unwrap();
    let spice = Put { rung: Some("spice"), unit: Some("dB"), ..Put::by("a") };
    let (proven, wrote) = store.put_entry("o1", "orders", "a/gain", &json!(4.2), spice.clone()).unwrap();
    assert!(wrote);
    assert!(proven.version == 2 && proven.rung.as_deref() == Some("spice"));
    let latest = store.latest("o1", "orders", "a/gain").unwrap().unwrap();
    assert_eq!((latest.version, latest.value.clone(), latest.rung.as_deref()), (2, json!(4.2), Some("spice")));
    let rungs: Vec<_> = store.history("o1", "orders", "a/gain", false).unwrap().into_iter().map(|h| h.rung).collect();
    assert_eq!(rungs, [Some("model".to_string()), Some("spice".to_string())]);

    let (_, again) = store.put_entry("o1", "orders", "a/gain", &json!(4.2), spice).unwrap();
    assert!(!again);
}

#[test]
fn test_same_value_with_a_new_unit_is_a_new_version() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "orders", "a/power", &json!(3), Put { rung: Some("spice"), unit: Some("mW"), ..Put::by("a") }).unwrap();
    let (relabelled, wrote) = store
        .put_entry("o1", "orders", "a/power", &json!(3), Put { rung: Some("spice"), unit: Some("uW"), ..Put::by("a") })
        .unwrap();
    assert!(wrote && relabelled.version == 2 && relabelled.unit.as_deref() == Some("uW"));
    assert_eq!(store.latest("o1", "orders", "a/power").unwrap().unwrap().unit.as_deref(), Some("uW"));
}

#[test]
fn test_rung_and_unit_none_are_compared_as_values() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "orders", "a/n", &json!(1), Put::by("a")).unwrap();
    let (_, same) = store.put_entry("o1", "orders", "a/n", &json!(1), Put::by("a")).unwrap();
    assert!(!same);
    let (_, rung_added) = store.put_entry("o1", "orders", "a/n", &json!(1), Put { rung: Some("model"), ..Put::by("a") }).unwrap();
    assert!(rung_added);
}

#[test]
fn test_latest_and_history_hide_hidden_entries_by_default() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let hidden = Put { hidden: true, ..Put::by("checker") };
    store.put_entry("o1", "tests", "a/case", &json!("public"), Put::by("checker")).unwrap();
    store.put_entry("o1", "tests", "a/case", &json!("secret-v2"), hidden.clone()).unwrap();
    store.put_entry("o1", "tests", "b/case", &json!("secret"), hidden).unwrap();

    // newest version of a/case is hidden: the default latest() sees nothing, not the older public one
    assert!(store.latest("o1", "tests", "a/case").unwrap().is_none());
    assert!(store.latest("o1", "tests", "b/case").unwrap().is_none());
    assert_eq!(store.latest_with_hidden("o1", "tests", "a/case").unwrap().unwrap().value, json!("secret-v2"));
    let b = store.latest_with_hidden("o1", "tests", "b/case").unwrap().unwrap();
    assert!(b.hidden);

    let values = |h: Vec<Entry>| h.into_iter().map(|e| e.value).collect::<Vec<_>>();
    assert_eq!(values(store.history("o1", "tests", "a/case", false).unwrap()), [json!("public")]);
    assert_eq!(
        values(store.history("o1", "tests", "a/case", true).unwrap()),
        [json!("public"), json!("secret-v2")]
    );
    assert!(store.history("o1", "tests", "b/case", false).unwrap().is_empty());
    let b_versions: Vec<_> = store.history("o1", "tests", "b/case", true).unwrap().iter().map(|h| h.version).collect();
    assert_eq!(b_versions, [1]);
}

#[test]
fn test_latest_visible_when_newest_is_visible_even_if_older_is_hidden() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "tests", "a/case", &json!("secret"), Put { hidden: true, ..Put::by("checker") }).unwrap();
    store.put_entry("o1", "tests", "a/case", &json!("open"), Put::by("checker")).unwrap();
    assert_eq!(store.latest("o1", "tests", "a/case").unwrap().unwrap().value, json!("open"));
    let values: Vec<_> = store.history("o1", "tests", "a/case", false).unwrap().into_iter().map(|h| h.value).collect();
    assert_eq!(values, [json!("open")]);
}

#[test]
fn test_hidden_version_still_counts_for_numbering() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "tests", "a/case", &json!("secret"), Put { hidden: true, ..Put::by("checker") }).unwrap();
    let (v2, wrote) = store.put_entry("o1", "tests", "a/case", &json!("open"), Put::by("checker")).unwrap();
    assert!(wrote && v2.version == 2);
}

#[test]
fn test_put_entry_value_comparison_is_canonical() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "journal", "k", &json!({"b": 1, "a": [1, 2]}), Put::by("a")).unwrap();
    let (_, changed) = store.put_entry("o1", "journal", "k", &json!({"a": [1, 2], "b": 1}), Put::by("a")).unwrap();
    assert!(!changed);
}

#[test]
fn test_hidden_entries_excluded_unless_asked() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "tests", "a/open", &json!("visible"), Put::by("checker")).unwrap();
    store.put_entry("o1", "tests", "a/hidden", &json!("secret"), Put { hidden: true, ..Put::by("checker") }).unwrap();
    let keys = |f: Find| store.entries("o1", "tests", f).unwrap().into_iter().map(|e| e.key).collect::<Vec<_>>();
    assert_eq!(keys(Find::default()), ["a/open"]);
    let all = Find { include_hidden: true, ..Default::default() };
    assert_eq!(keys(all.clone()), ["a/hidden", "a/open"]);
    let hidden = store.entries("o1", "tests", all).unwrap().into_iter().next().unwrap();
    assert!(hidden.hidden);
    assert_eq!(hidden.value, json!("secret"));
}

#[test]
fn test_prefix_with_underscore_and_percent_is_literal() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "orders", "my_task/x", &json!(1), Put::by("my_task")).unwrap();
    store.put_entry("o1", "orders", "myXtask/x", &json!(2), Put::by("myXtask")).unwrap();
    store.put_entry("o1", "orders", "my%/y", &json!(3), Put::by("my")).unwrap();
    store.put_entry("o1", "orders", "myZ/y", &json!(4), Put::by("my")).unwrap();
    let keys = |prefix: &str| {
        let found = store.entries("o1", "orders", Find { prefix: Some(prefix), ..Default::default() }).unwrap();
        found.into_iter().map(|e| e.key).collect::<Vec<_>>()
    };
    assert_eq!(keys("my_"), ["my_task/x"]);
    assert_eq!(keys("my%"), ["my%/y"]);
    // plain prefix "my" matches all four; ordered by key (ASCII: % < X < Z < _)
    assert_eq!(keys("my"), ["my%/y", "myXtask/x", "myZ/y", "my_task/x"]);
}

#[test]
fn test_author_filter() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "orders", "a/one", &json!(1), Put::by("a")).unwrap();
    store.put_entry("o1", "orders", "b/one", &json!(2), Put::by("b")).unwrap();
    let got = store.entries("o1", "orders", Find { author: Some("b"), ..Default::default() }).unwrap();
    let pairs: Vec<_> = got.iter().map(|e| (e.key.as_str(), e.author.as_str())).collect();
    assert_eq!(pairs, [("b/one", "b")]);
}

#[test]
fn test_latest_only_false_returns_all_versions() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.put_entry("o1", "library", "blk", &json!("v1"), Put::by("a")).unwrap();
    store.put_entry("o1", "library", "blk", &json!("v2"), Put::by("a")).unwrap();
    store.put_entry("o1", "library", "other", &json!("x"), Put::by("a")).unwrap();

    let latest: Vec<_> = store.entries("o1", "library", Find::default()).unwrap()
        .iter().map(|e| (e.key.clone(), e.version)).collect();
    assert_eq!(latest, [("blk".to_string(), 2), ("other".to_string(), 1)]);

    let every: Vec<_> = store.entries("o1", "library", Find { all_versions: true, ..Default::default() }).unwrap()
        .iter().map(|e| (e.key.clone(), e.version, e.value.clone())).collect();
    assert_eq!(every, [
        ("blk".to_string(), 1, json!("v1")),
        ("blk".to_string(), 2, json!("v2")),
        ("other".to_string(), 1, json!("x")),
    ]);
}

#[test]
fn test_canaries_lists_every_hidden_tests_marker_once() {
    let (_dir, store) = fixture();
    let hidden = Put { hidden: true, ..Put::by("t") };
    let values = [
        json!({"canary": "A", "files": {}}),
        json!({"canary": "B"}),
        json!({"canary": "A", "files": {"x": 1}}),
        json!({"items": [1]}),
    ];
    for value in values {
        store.put_entry("order-1", "tests", "t/hidden", &value, hidden.clone()).unwrap();
    }
    store.put_entry("order-1", "tests", "t/open", &json!({"canary": "shown"}), Put::by("t")).unwrap();
    store.put_entry("order-2", "tests", "t/hidden", &json!({"canary": "C"}), hidden).unwrap();
    let mut found = store.canaries("order-1").unwrap();
    found.sort();
    assert_eq!(found, ["A", "B"]);
}

// ───────────────────────── attempts ─────────────────────────

#[test]
fn test_attempts_start_finish() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let a1 = store.start_attempt(&Attempt::new("o1", "a", 1, 0, "maker", "/w/1")).unwrap();
    let a2 = store.start_attempt(&Attempt::new("o1", "a", 2, 0, "maker", "/w/2")).unwrap();
    let b1 = store.start_attempt(&Attempt::new("o1", "b", 1, 0, "checker", "/w/3")).unwrap();

    store.finish_attempt(a1, "fail", 0.75, "missed the band").unwrap();
    let got = store.get_attempt(a1).unwrap().unwrap();
    assert_eq!(got.outcome, "fail");
    assert_eq!(got.cost_usd, 0.75);
    assert_eq!(got.summary, "missed the band");
    assert!(got.ended_at.is_some_and(|end| end >= got.started_at));
    assert_eq!(got.id, Some(a1));

    let running = store.get_attempt(a2).unwrap().unwrap();
    assert_eq!(running.outcome, "running");
    assert!(running.ended_at.is_none());
    assert!(store.get_attempt(9999).unwrap().is_none());

    let ids_of = |found: Vec<Attempt>| found.iter().filter_map(|a| a.id).collect::<Vec<_>>();
    assert_eq!(ids_of(store.attempts("o1", Some("a")).unwrap()), [a1, a2]);
    assert_eq!(ids_of(store.attempts("o1", None).unwrap()), [a1, a2, b1]);
    assert!(matches!(store.finish_attempt(9999, "pass", 0.0, ""), Err(Error::NotFound(_))));
}

// ───────────────────────── events ─────────────────────────

#[test]
fn test_events_after_id_and_limit() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let ids: Vec<i64> = (0..5)
        .map(|i| {
            let event = Event {
                task_id: Some("a".into()),
                loop_id: Some("loop-1".into()),
                data: json!({"i": i}),
                ..Event::new("o1", "claim", format!("step {i}"))
            };
            store.add_event(&event).unwrap()
        })
        .collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]) && ids.len() == 5);
    assert_eq!(store.last_event_id("o1").unwrap(), ids[4]);
    assert_eq!(store.last_event_id("nothing").unwrap(), 0);

    let all_ev = store.events("o1", 0, 200, false).unwrap();
    let messages: Vec<_> = all_ev.iter().map(|e| e.message.clone()).collect();
    assert_eq!(messages, (0..5).map(|i| format!("step {i}")).collect::<Vec<_>>());
    assert_eq!(all_ev[0].data, json!({"i": 0}));
    assert_eq!(all_ev[0].loop_id.as_deref(), Some("loop-1"));

    let after = store.events("o1", ids[1], 200, false).unwrap();
    assert_eq!(after.iter().filter_map(|e| e.id).collect::<Vec<_>>(), ids[2..]);

    let limited = store.events("o1", ids[0], 2, false).unwrap();
    assert_eq!(limited.iter().filter_map(|e| e.id).collect::<Vec<_>>(), ids[1..3]);

    store.add_event(&Event::new("other", "order", "elsewhere")).unwrap();
    assert!(store.events("o1", 0, 200, false).unwrap().iter().all(|e| e.order_id == "o1"));
}

#[test]
fn test_events_can_give_the_newest_ones_oldest_first() {
    let (_dir, store) = fixture();
    for oid in ["order-1", "order-2"] {
        store.create_order(oid, oid, &json!({}), &json!({}), &[]).unwrap();
    }
    for i in 0..12 {
        for (oid, word) in [("order-1", "one"), ("order-2", "two")] {
            let event = Event { ts: i as f64, ..Event::new(oid, "log", format!("{word} {i}")) };
            store.add_event(&event).unwrap();
        }
    }
    let said: Vec<_> = store.events("order-1", 0, 3, true).unwrap().into_iter().map(|e| e.message).collect();
    assert_eq!(said, ["one 9", "one 10", "one 11"]);
    let first: Vec<_> = store.events("order-1", 0, 2, false).unwrap().into_iter().map(|e| e.message).collect();
    assert_eq!(first, ["one 0", "one 1"]);
    let last = store.events("order-1", 0, 1, true).unwrap()[0].id.unwrap();
    assert!(store.events("order-1", last, 200, true).unwrap().is_empty());
}

// ───────────────────────── council ─────────────────────────

#[test]
fn test_council_records() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store.add_council("o1", "a", &json!({"choice": "more budget", "argument": "close"})).unwrap();
    store.add_council("o1", "b", &json!({"choice": "park the order", "argument": "no path"})).unwrap();
    store.add_council("o1", "a", &json!({"choice": "the fallback", "argument": "try again"})).unwrap();

    let everything = store.council("o1", None).unwrap();
    let task_ids: Vec<_> = everything.iter().map(|r| r["task_id"].as_str().unwrap().to_string()).collect();
    assert_eq!(task_ids, ["a", "b", "a"]);
    assert_eq!(everything[0]["choice"], "more budget");
    assert!(everything.iter().all(|r| ["id", "task_id", "created_at"].iter().all(|k| r.get(*k).is_some())));

    let only_a = store.council("o1", Some("a")).unwrap();
    let choices: Vec<_> = only_a.iter().map(|r| r["choice"].as_str().unwrap().to_string()).collect();
    assert_eq!(choices, ["more budget", "the fallback"]);
    assert!(store.council("o1", Some("zzz")).unwrap().is_empty());
}

// ───────────────────────── settings ─────────────────────────

#[test]
fn test_settings() {
    let (_dir, store) = fixture();
    assert!(store.get_settings().unwrap().is_none());
    store.put_settings(&json!({"pool_size": 10, "autostart": true})).unwrap();
    assert_eq!(store.get_settings().unwrap(), Some(json!({"pool_size": 10, "autostart": true})));
    store.put_settings(&json!({"pool_size": 4})).unwrap();
    assert_eq!(store.get_settings().unwrap(), Some(json!({"pool_size": 4})));
}

// ───────────────────────── transactions ─────────────────────────

#[test]
fn test_transaction_that_raises_rolls_back_both_writes() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let result = store.transaction(|| -> Result<()> {
        store.put_entry("o1", "orders", "a/x", &json!(1), Put::by("a"))?;
        store.update_order("o1", OrderUpdate { note: Some("should vanish".into()), ..Default::default() })?;
        Err(Error::other("boom"))
    });
    assert!(result.is_err());
    assert!(store.latest("o1", "orders", "a/x").unwrap().is_none());
    assert_eq!(store.get_order("o1").unwrap().unwrap().note.as_deref(), Some(""));
}

#[test]
fn test_transaction_commits_on_success() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store
        .transaction(|| -> Result<()> {
            store.put_entry("o1", "orders", "a/x", &json!(1), Put::by("a"))?;
            store.update_order("o1", OrderUpdate { note: Some("kept".into()), ..Default::default() })?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.latest("o1", "orders", "a/x").unwrap().unwrap().value, json!(1));
    assert_eq!(store.get_order("o1").unwrap().unwrap().note.as_deref(), Some("kept"));
}

#[test]
fn test_nested_transactions_compose() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store
        .transaction(|| -> Result<()> {
            store.put_entry("o1", "orders", "a/outer", &json!(1), Put::by("a"))?;
            store.transaction(|| -> Result<()> {
                store.put_entry("o1", "orders", "a/inner", &json!(2), Put::by("a"))?;
                Ok(())
            })?;
            store.put_entry("o1", "orders", "a/outer2", &json!(3), Put::by("a"))?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.latest("o1", "orders", "a/outer").unwrap().unwrap().value, json!(1));
    assert_eq!(store.latest("o1", "orders", "a/inner").unwrap().unwrap().value, json!(2));
    assert_eq!(store.latest("o1", "orders", "a/outer2").unwrap().unwrap().value, json!(3));
}

#[test]
fn test_failing_nested_write_leaves_outer_work_and_only_its_own_undone() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store
        .transaction(|| -> Result<()> {
            store.put_entry("o1", "orders", "a/outer", &json!(1), Put::by("a"))?;
            let inner = store.transaction(|| -> Result<()> {
                store.put_entry("o1", "orders", "a/inner", &json!(2), Put::by("a"))?;
                Err(Error::invalid("inner failed"))
            });
            assert!(matches!(inner, Err(Error::Invalid(_))));
            store.put_entry("o1", "orders", "a/after", &json!(3), Put::by("a"))?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.latest("o1", "orders", "a/outer").unwrap().unwrap().value, json!(1));
    assert!(store.latest("o1", "orders", "a/inner").unwrap().is_none());
    assert_eq!(store.latest("o1", "orders", "a/after").unwrap().unwrap().value, json!(3));
}

#[test]
fn test_transaction_that_panics_rolls_back_and_the_next_call_works() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        store.transaction(|| -> Result<()> {
            store.put_entry("o1", "orders", "a/x", &json!(1), Put::by("a"))?;
            panic!("boom");
        })
    }));
    assert!(outcome.is_err());
    assert!(store.latest("o1", "orders", "a/x").unwrap().is_none());
    assert_eq!(store.inner.lock().depth.get(), 0);

    // the next outermost call is a real BEGIN, and nested calls are savepoints again
    store
        .transaction(|| -> Result<()> {
            store.put_entry("o1", "orders", "a/y", &json!(2), Put::by("a"))?;
            store.transaction(|| -> Result<()> {
                store.put_entry("o1", "orders", "a/z", &json!(3), Put::by("a"))?;
                Ok(())
            })
        })
        .unwrap();
    assert_eq!(store.latest("o1", "orders", "a/y").unwrap().unwrap().value, json!(2));
    assert_eq!(store.latest("o1", "orders", "a/z").unwrap().unwrap().value, json!(3));
}

// ───────────────────────── threads ─────────────────────────

#[test]
fn test_eight_threads_writing_concurrently() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);

    let results: Vec<Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let store = &store;
                scope.spawn(move || -> Result<()> {
                    let author = format!("t{t}");
                    for i in 0..50 {
                        store.put_entry("o1", "orders", &format!("t{t}/n{i}"), &json!(i), Put::by(&author))?;
                        store.put_entry("o1", "journal", "shared", &json!(format!("{t}-{i}")), Put::by(&author))?;
                    }
                    Ok(())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("a writer thread did not panic")).collect()
    });
    assert!(results.iter().all(Result::is_ok), "{results:?}");

    let per_key = store.entries("o1", "orders", Find { all_versions: true, ..Default::default() }).unwrap();
    assert_eq!(per_key.len(), 8 * 50);
    assert!(per_key.iter().all(|e| e.version == 1));

    let shared = store.history("o1", "journal", "shared", false).unwrap();
    assert_eq!(shared.iter().map(|h| h.version).collect::<Vec<_>>(), (1..=8 * 50).collect::<Vec<_>>());
    let distinct: std::collections::HashSet<String> = shared.iter().map(|h| h.value.to_string()).collect();
    assert_eq!(distinct.len(), 8 * 50);
}

#[test]
fn test_eight_threads_put_entries_and_read_states_at_once() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", Some((0..8).map(|t| make_task(&format!("t{t}"))).collect()));

    let results: Vec<Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let store = &store;
                scope.spawn(move || -> Result<()> {
                    let task = format!("t{t}");
                    let author = task.clone();
                    for i in 0..50 {
                        store.put_entry("o1", "orders", &format!("{task}/n{i}"), &json!(i), Put::by(&author))?;
                        store.save_state(&TaskState { progress: Some(i as f64 / 50.0), ..TaskState::new("o1", &task) })?;
                        let seen = store.list_states("o1")?;
                        assert!(seen.len() <= 8);
                        let mine = store.get_state("o1", &task)?;
                        assert_eq!(mine.task_id, task);
                    }
                    Ok(())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("a thread did not panic")).collect()
    });
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(store.list_states("o1").unwrap().len(), 8);
    assert_eq!(store.entries("o1", "orders", Find::default()).unwrap().len(), 8 * 50);
}

// ───────────────────────── memory database ─────────────────────────

#[test]
fn test_memory_database_works() {
    let s = Store::memory().unwrap();
    s.create_order("m1", "mem", &json!({}), &json!({}), &[make_task("a")]).unwrap();
    s.put_entry("m1", "orders", "a/x", &json!(7), Put::by("a")).unwrap();
    assert_eq!(s.latest("m1", "orders", "a/x").unwrap().unwrap().value, json!(7));
    assert_eq!(ids(&s.order_tasks("m1").unwrap(), |t| t.id.clone()), ["a"]);
}

// ───────────────────────── spend and errors on task states (DESIGN §5.4) ─────────────────────────

#[test]
fn test_spend_and_errors_round_trip() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    store
        .save_state(&TaskState { spent_usd: 0.25, spent_total_usd: 1.5, errors: 2, ..TaskState::new("o1", "a") })
        .unwrap();
    let got = store.get_state("o1", "a").unwrap();
    assert_eq!((got.spent_usd, got.spent_total_usd, got.errors), (0.25, 1.5, 2));
}

#[test]
fn test_state_saved_without_the_new_fields_loads_with_defaults() {
    let (_dir, store) = fixture();
    new_order(&store, "o1", None);
    let mut old = TaskState::new("o1", "a").to_value();
    for k in ["spent_total_usd", "errors"] {
        old.as_object_mut().unwrap().remove(k);
    }
    {
        let inner = store.inner.lock();
        inner
            .conn
            .execute(
                "INSERT OR REPLACE INTO task_states (order_id, task_id, state) VALUES (?, ?, ?)",
                params!["o1", "a", old.to_string()],
            )
            .unwrap();
    }
    let got = store.get_state("o1", "a").unwrap();
    assert_eq!((got.spent_total_usd, got.errors), (0.0, 0));
}

#[test]
fn test_the_same_value_on_newer_inputs_keeps_its_version_and_moves_its_provenance() {
    let (_dir, store) = fixture();
    let one = [json!({"page": "orders", "key": "a/x", "version": 1})];
    let two = [json!({"page": "orders", "key": "a/x", "version": 2})];
    store.put_entry("order-1", "orders", "b/y", &json!(5), Put { inputs: &one, ..Put::by("b") }).unwrap();
    let (entry, new) = store.put_entry("order-1", "orders", "b/y", &json!(5), Put { inputs: &two, ..Put::by("b") }).unwrap();
    assert!(!new && entry.version == 1);
    assert_eq!(entry.inputs, two);
    assert_eq!(store.latest("order-1", "orders", "b/y").unwrap().unwrap().inputs, two);
    // a writer that names no inputs changes nothing
    store.put_entry("order-1", "orders", "b/y", &json!(5), Put::by("b")).unwrap();
    assert_eq!(store.latest("order-1", "orders", "b/y").unwrap().unwrap().inputs, two);
}

// ───────────────────────── a database made by the Python factory ─────────────────────────

/// Makes a database with the Python store, reads it here, and writes the same values again: nothing may be new.
#[test]
fn test_opens_a_database_made_by_python() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the repository root");
    let dir = tempfile::tempdir().expect("a temp folder");
    let db = dir.path().join("factory.sqlite");
    let script = r#"
import sys
from pathlib import Path
from factory.store import Store
s = Store(Path(sys.argv[1]))
s.create_order("py-1", "Made in Python", {"spec": "ü"}, {"pool_size": 3}, [])
values = {
    "tiny": 1e-05, "huge": 1e+16, "tenth": 0.1, "whole_float": 3.0, "whole": 7,
    "text": "ü", "nested": {"b": [1, 2.5, None], "a": {"ü": True}},
}
for key, value in values.items():
    s.put_entry("py-1", "orders", "py/" + key, value, author="py", rung="model", unit="ü")
s.close()
"#;
    let made = std::process::Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(&db)
        .env("PYTHONPATH", &root)
        .current_dir(dir.path())
        .output()
        .expect("python3 runs");
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));

    let store = Store::open(&db).unwrap();
    assert_eq!(store.get_order("py-1").unwrap().unwrap().name, "Made in Python");
    let rust_values = [
        ("tiny", json!(1e-5)),
        ("huge", json!(1e16)),
        ("tenth", json!(0.1)),
        ("whole_float", json!(3.0)),
        ("whole", json!(7)),
        ("text", json!("ü")),
        ("nested", json!({"b": [1, 2.5, null], "a": {"ü": true}})),
    ];
    for (key, value) in &rust_values {
        let page_key = format!("py/{key}");
        let stored = store.latest("py-1", "orders", &page_key).unwrap().unwrap();
        assert_eq!(stored.version, 1, "{key}");
        assert_eq!(stored.value, *value, "{key}");
        let (again, new) = store
            .put_entry("py-1", "orders", &page_key, value, Put { rung: Some("model"), unit: Some("ü"), ..Put::by("py") })
            .unwrap();
        assert!(!new, "{key} became a new version");
        assert_eq!(again.version, 1, "{key}");
    }
}
