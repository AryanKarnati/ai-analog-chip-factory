//! Tests for orders.rs: the commands that read or change one order. The engine is driven for real: a task is claimed and
//! posted the way a maker posts it, and a person task is signed when its needs are done.

use super::*;
use crate::cli::Command;
use crate::cli::testkit::{args, factory, parse, shell};
use crate::factory::Factory;
use indexmap::IndexMap;
use factory_core::contracts::{FOUNDRY_LEASE, Status};
use factory_core::store::Put;
use serde_json::json;
use std::path::Path;

/// Claims `tid` (other tasks claimed on the way stay on their leases) and posts a maker's answer for it, with one file
/// whose name needs care in a path. Mirrors the Python test's `_post_one`.
fn post_one(f: &Factory, oid: &str, tid: &str, folder: &Path) {
    take(f, oid, tid);
    std::fs::create_dir_all(folder.join("outputs")).unwrap();
    std::fs::write(folder.join("outputs").join("top cell #1.gds"), b"GDS").unwrap();
    let page = f.engine.home_page(oid, tid).unwrap().unwrap();
    let number = json!({"name": "ops", "value": 42, "unit": "ops", "page": page});
    let mut answer = json!({"summary": "<b>made</b>", "numbers": [number], "library": [], "requests": [], "tools": [],
                            "journal": [], "artifacts": ["outputs/top cell #1.gds"], "decision_needed": null});
    if f.engine.task_def(oid, tid).unwrap().has_tool("seal-tests") {
        std::fs::write(folder.join("items.json"), r#"["one", "two"]"#).unwrap();
        answer["seal"] = json!([{"file": "items.json"}]);
    }
    let used = f.engine.state(oid, tid).unwrap().claim_inputs;
    f.engine.post(oid, tid, "loop-01", None, &answer, &used, Some(folder), false).unwrap();
}

/// Claims tasks until `tid` is the one claimed. Panics when it never comes off the ready list.
fn take(f: &Factory, oid: &str, tid: &str) {
    for _ in 0..500 {
        let got = f.engine.claim(oid, "loop-01").unwrap().unwrap_or_else(|| panic!("{tid} never became ready"));
        if got == tid {
            return;
        }
    }
    panic!("could not take {tid}");
}

/// Places a pilot order with the command, and returns its id.
fn place_pilot(runs: &str) -> String {
    let said = shell(&["order", "--preset", "pilot", "--runs", runs]);
    assert_eq!(said.code, 0, "{}", said.err);
    said.out.trim().to_string()
}

fn settings_of(f: &Factory, oid: &str) -> Value {
    f.store.get_order(oid).unwrap().unwrap().settings
}

#[test]
fn test_no_command_prints_help_and_fails() {
    assert!(parse(&[]).unwrap().command.is_none());
}

#[test]
fn test_order_then_status() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    let said = shell(&["order", "--preset", "pilot", "--runs", r]);
    assert_eq!((said.code, said.out.as_str()), (0, "order-1\n"));

    let said = shell(&["status", "order-1", "--runs", r]);
    assert_eq!(said.code, 0, "{}", said.err);
    assert!(said.out.contains("order-1"));
    assert!(said.out.contains("running"));
    assert!(said.out.contains("ready 7"));
    assert!(said.out.contains("Last events:"));
}

#[test]
fn test_status_of_unknown_order() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("runs");
    let said = shell(&["status", "order-42", "--runs", r.to_str().unwrap()]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("order-42"));
}

#[test]
fn test_sign_refusal_has_a_sentence() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("runs");
    let r = r.to_str().unwrap();
    place_pilot(r);
    let said = shell(&["sign", "order-1", "trace-ops", "--as", "Ana", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("not a person task"));
}

#[test]
fn test_sign_unknown_task() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("runs");
    let r = r.to_str().unwrap();
    place_pilot(r);
    let said = shell(&["sign", "order-1", "no-such-task", "--as", "Ana", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("no-such-task"));
}

#[test]
fn test_sign_shows_each_covered_task_and_passes_those_versions() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    place_pilot(runs.to_str().unwrap());
    // the person task waits for survey-prior: a maker posts it for real, then the person signs
    let f = factory(&runs);
    post_one(&f, "order-1", "survey-prior", &dir.path().join("maker"));
    let Command::Sign(a) = args(&["sign", "order-1", "sign-access", "--as", "Ana", "--runs", "unused"]) else {
        panic!("not sign")
    };
    // the engine's call is recorded, then it runs for real
    let passed = std::cell::RefCell::new(Vec::new());
    let record = |order: &str, task: &str, signer: &str, note: &str, seen: Option<&IndexMap<String, i64>>,
                  decisions: Option<&IndexMap<String, i64>>| {
        passed.borrow_mut().push((seen.cloned(), decisions.cloned()));
        f.engine.sign(order, task, signer, note, seen, decisions)
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut con = Console { out: &mut out, err: &mut err, machine: factory_agents::machine::Machine::here() };
    assert!(sign_with(&a, &f, &mut con, &record).unwrap());
    let said = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines[0], "Survey prior chips, shortlist processes: version 1, 1 file", "{said}");
    assert_eq!(lines.last().copied(), Some("sign-access is signed by Ana."));
    let versions: IndexMap<String, i64> = [("survey-prior".to_string(), 1)].into_iter().collect();
    let decisions: IndexMap<String, i64> = [("survey-prior".to_string(), 0)].into_iter().collect();
    assert_eq!(*passed.borrow(), vec![(Some(versions), Some(decisions))]);
}

#[test]
fn test_foundry_with_nothing_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("runs");
    let r = r.to_str().unwrap();
    place_pilot(r);
    let said = shell(&["foundry", "order-1", "--accept", "--report", "fine", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("Nothing is waiting for the foundry."));
}

#[test]
fn test_foundry_needs_accept_or_reject() {
    assert!(parse(&["foundry", "order-1", "--report", "x"]).is_err());
}

#[test]
fn test_order_live_applies_the_live_settings_to_that_order_only() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    let live = shell(&["order", "--preset", "pilot", "--live", "--runs", r]);
    assert_eq!(live.code, 0, "{}", live.err);
    let live_id = live.out.trim().to_string();
    let plain_id = place_pilot(r);

    let f = factory(&runs);
    assert_eq!(settings_of(&f, &live_id)["maker"]["type"], "claude-code");
    assert_eq!(settings_of(&f, &plain_id)["maker"]["type"], "dryrun");
    assert_eq!(f.store.get_settings().unwrap().unwrap()["maker"]["type"], "dryrun");
}

#[test]
fn test_order_takes_a_name_and_a_model_folder() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let folder = dir.path().join("weights");
    std::fs::create_dir_all(&folder).unwrap();
    let said = shell(&["order", "--preset", "pilot", "--name", "Mine", "--model-path", folder.to_str().unwrap(),
                       "--runs", runs.to_str().unwrap()]);
    assert_eq!(said.code, 0, "{}", said.err);
    let oid = said.out.trim().to_string();
    let o = factory(&runs).store.get_order(&oid).unwrap().unwrap();
    assert_eq!(o.name, "Mine");
    assert_eq!(o.form["model_path"], folder.to_str().unwrap());
}

#[test]
fn test_order_with_a_missing_model_folder_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let missing = dir.path().join("nope");
    let said = shell(&["order", "--preset", "pilot", "--model-path", missing.to_str().unwrap(),
                       "--runs", runs.to_str().unwrap()]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains(&format!("There is no folder at {}.", missing.display())), "{}", said.err);
}

#[test]
fn test_change_sets_fields_and_refuses_unknown_ones() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    let oid = place_pilot(r);
    let said = shell(&["change", "order-1", "--set", "targets.tokens_per_s=10000", "--set", "budget_usd=5000", "--runs", r]);
    assert_eq!(said.code, 0, "{}", said.err);
    assert!(said.out.starts_with("Changed: ") && said.out.contains("budget_usd"));
    let form = factory(&runs).store.get_order(&oid).unwrap().unwrap().form;
    assert_eq!(form["targets"]["tokens_per_s"].as_f64(), Some(10000.0));
    assert_eq!(form["budget_usd"].as_f64(), Some(5000.0));

    let said = shell(&["change", "order-1", "--set", "nope=1", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("There is no field named nope in an order."));
    assert_eq!(shell(&["change", "order-1", "--set", "targets.nope=1", "--runs", r]).code, 1);
    let said = shell(&["change", "order-1", "--set", "budget_usd", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("FIELD=VALUE"));
    assert_eq!(shell(&["change", "order-42", "--set", "budget_usd=1", "--runs", r]).code, 1);
}

#[test]
fn test_foundry_checksums_and_no_checksums_reach_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    // the foundry check is the manual one, which the live settings carry
    let live = shell(&["order", "--preset", "pilot", "--live", "--runs", r]);
    assert_eq!(live.code, 0, "{}", live.err);
    let oid = live.out.trim().to_string();
    // the files sit at the foundry: the state the engine reads for it
    let f = factory(&runs);
    let mut st = f.store.get_state(&oid, "finish-gdsii").unwrap();
    st.status = Status::Active;
    st.lease = Some(FOUNDRY_LEASE.into());
    f.store.save_state(&st).unwrap();
    drop(f);

    // no checksums and none said to be shown: the engine refuses
    let said = shell(&["foundry", &oid, "--accept", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("Paste the checksums the foundry shows, or say that it shows none."), "{}", said.err);

    // a checksum that no signed file has: the engine reads the file's text
    let sums = dir.path().join("sums.txt");
    std::fs::write(&sums, format!("{}\n", "a".repeat(64))).unwrap();
    let said = shell(&["foundry", &oid, "--accept", "--checksums", sums.to_str().unwrap(), "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("The foundry holds a file that was not signed"), "{}", said.err);

    let missing = dir.path().join("none.txt");
    let said = shell(&["foundry", &oid, "--accept", "--checksums", missing.to_str().unwrap(), "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("There is no readable checksums file"));

    // none shown: the engine accepts the files
    let said = shell(&["foundry", &oid, "--accept", "--no-checksums", "--runs", r]);
    assert_eq!(said.code, 0, "{}", said.err);
    assert_eq!(said.out.trim(), "The foundry accepted the files for finish-gdsii.");

    // the two checksum flags exclude each other
    assert!(parse(&["foundry", &oid, "--accept", "--checksums", "x", "--no-checksums"]).is_err());
}

#[test]
fn test_show_lists_done_tasks_and_one_task_with_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    place_pilot(r);
    let said = shell(&["show", "order-1", "--runs", r]);
    assert_eq!((said.code, said.out.as_str()), (0, "No task is done yet.\n"));
    let said = shell(&["show", "order-1", "no-such-task", "--runs", r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("There is no task named no-such-task"));

    let f = factory(&runs);
    let tid = "trace-ops";
    post_one(&f, "order-1", tid, &dir.path().join("maker"));
    drop(f);

    let said = shell(&["show", "order-1", "--runs", r]);
    assert_eq!(said.code, 0, "{}", said.err);
    assert!(said.out.contains(&tid) && said.out.contains("<b>made</b>"));
    let said = shell(&["show", "order-1", &tid, "--runs", r]);
    assert_eq!(said.code, 0, "{}", said.err);
    let out: Vec<&str> = said.out.lines().collect();
    assert!(out[0].ends_with(&format!("({tid}): done")));
    assert_eq!(out[1], "Summary: <b>made</b>");
    assert!(out.iter().any(|l| l.starts_with("  ops = 42 ops (rung ")));
    let paths: Vec<&&str> = out.iter().filter(|l| l.starts_with("  /")).collect();
    assert_eq!(paths.len(), 1);
    let path = Path::new(paths[0].trim());
    assert!(path.is_file());
    assert_eq!(path.file_name().unwrap(), "top cell #1.gds");
}

#[test]
fn test_change_refuses_what_is_no_number() {
    let cases = [
        ("budget_usd", "lots", "budget_usd must be a number above 0."),
        ("targets.tokens_per_s", "0", "targets.tokens_per_s must be a number above 0."),
        ("targets.context_len", "1.5", "targets.context_len must be a whole number above 0."),
        ("targets.accuracy_floor", "2", "targets.accuracy_floor must be a number above 0 and at most 1."),
        ("targets.users_per_chip", "true", "targets.users_per_chip must be a whole number above 0."),
    ];
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("runs");
    let r = r.to_str().unwrap();
    place_pilot(r);
    for (field, value, said_text) in cases {
        let set = format!("{field}={value}");
        let said = shell(&["change", "order-1", "--set", &set, "--runs", r]);
        assert_eq!(said.code, 1, "{set}");
        assert_eq!(said.err.trim(), said_text, "{set}");
    }
}

#[test]
fn test_cli_registry_resolves_maker_built_tools_under_the_runs_folder() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs-here");
    let r = runs.to_str().unwrap();
    place_pilot(r);
    let f = factory(&runs);
    assert_eq!(f.runs_dir, runs);
    let name = f.tools.names().iter().find(|n| !f.tools.is_ruler(n)).unwrap().clone();
    let built = runs.join("order-1").join("built").join("tool.py");
    std::fs::create_dir_all(built.parent().unwrap()).unwrap();
    std::fs::write(&built, "print('built by a maker')\n").unwrap();
    let entry = json!({"name": name, "path": "built/tool.py"});
    f.store.put_entry("order-1", "tools", &name, &entry, Put::by("test")).unwrap();
    let dest = dir.path().join("dest");
    let out = f.tools.materialize("order-1", &f.store, &dest, std::slice::from_ref(&name)).unwrap();
    assert_eq!(out.index[&name]["status"], "ready");
    assert_eq!(out.index[&name]["path"], built.to_string_lossy().as_ref());
}

#[test]
fn test_change_refuses_a_number_too_large_for_a_float_and_a_list_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs.to_str().unwrap();
    let oid = place_pilot(r);
    let before = factory(&runs).store.get_order(&oid).unwrap().unwrap().form;
    for set in ["budget_usd=1e999", "budget_usd=-1e999", "targets.tokens_per_s=1e999", "name={\"a\":1}", "name=[1,2]"] {
        let said = shell(&["change", "order-1", "--set", set, "--runs", r]);
        assert_eq!(said.code, 1, "{set}: {}", said.out);
    }
    let said = shell(&["change", "order-1", "--set", "name={\"a\":1}", "--runs", r]);
    assert_eq!(said.err.trim(), "name must be text.");
    let after = factory(&runs).store.get_order(&oid).unwrap().unwrap().form;
    assert_eq!(after, before);
}

#[test]
fn test_a_runs_path_that_is_a_file_is_named_in_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("runs");
    std::fs::write(&file, b"not a folder").unwrap();
    let said = shell(&["order", "--preset", "pilot", "--runs", file.to_str().unwrap()]);
    assert_eq!(said.code, 1);
    assert_eq!(said.err.trim(), format!("The factory cannot write to {}: a file is in its way.", file.display()));
}
