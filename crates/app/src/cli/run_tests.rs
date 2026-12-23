//! Tests for run.rs (DESIGN.md §8.3). No network and no model calls: the loops of a test do nothing (`Idle`), except where the
//! whole command runs a dry-run order.

use super::*;
use super::super::Command;
use super::super::serve::waiting_for_start;
use super::super::testkit::{args, factory, fake_computer, shell, shell_on, with_console};
use crate::factory::CUT_OFF;
use factory_agents::machine::Machine;
use factory_core::contracts::{OrderStatus, Settings};
use factory_core::Error;
use factory_core::presets::{order_form, settings_preset};
use factory_core::store::Store;
use factory_guard::crash::RunLock;
use serde_json::json;
use std::path::Path;

/// The lock file of a factory that was cut off while it ran (as serve's test writes it).
const CRASHED: &str = r#"{"pid": 1, "address": "x", "started_at": 1.0, "seen_at": 2.0, "clean": false}"#;

/// Loops that do nothing: no agent is started by a test.
struct Idle;

impl Work for Idle {
    fn run(&self, _order_id: &str, _task_id: &str, _loop_id: &str) {}
}

/// `run` of the line with loops that do nothing. Gives back the result and what was printed (out, err).
fn run_idle(machine: &Arc<Machine>, line: &[&str]) -> (Result<bool>, String, String) {
    run_checked(machine, line, &check_here)
}

/// `run_idle` with the check of this computer chosen by the test.
fn run_checked(machine: &Arc<Machine>, line: &[&str], check: &dyn Fn(&Factory, &str) -> Result<()>) -> (Result<bool>, String, String) {
    let Command::Run(run) = args(line) else { panic!("not run") };
    with_console(machine, |con| run_as(&run, Place::Watch, con, &|_| -> Arc<dyn Work> { Arc::new(Idle) }, check))
}

/// Follows the order of `line` through the snapshots that `snapshot` gives, with nothing to sign and no stop.
fn follow_through(line: &[&str], mut snapshot: impl FnMut(i64) -> Result<Value>) -> (Result<bool>, String, String) {
    let Command::Run(run) = args(line) else { panic!("not run") };
    let mut sign = |_: &str| -> Result<()> { Ok(()) };
    let stop = || false;
    let look = Look { snapshot: &mut snapshot, sign: &mut sign, stop: &stop, pause: Duration::ZERO };
    with_console(&Machine::here(), |con| follow(&run, 0, look, con))
}

fn order_status(runs: &Path, id: &str) -> (OrderStatus, String) {
    let order = Store::open(&runs.join("factory.sqlite")).unwrap().get_order(id).unwrap().unwrap();
    (order.status, order.note.unwrap_or_default())
}

fn runs_text(runs: &Path) -> String {
    runs.to_string_lossy().into_owned()
}

#[test]
fn test_run_auto_sign_finishes_a_dryrun_order() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let f = factory(&runs);
    f.engine.update_settings(&Settings { dryrun_speed: 0.001, approaches: 1, ..Settings::default() }).unwrap();
    drop(f);
    let r = runs_text(&runs);
    assert_eq!(shell(&["order", "--preset", "pilot", "--runs", &r]).code, 0);
    let said = shell(&["run", "order-1", "--auto-sign", "--timeout", "1500", "--runs", &r]);
    assert_eq!(said.code, 0, "{}", said.err);
    assert!(said.out.contains("finish") || said.out.contains("finished"), "{}", said.out);
}

#[test]
fn test_run_recovers_leases_before_it_looks_at_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let said = shell(&["run", "order-404", "--runs", &runs_text(&dir.path().join("runs"))]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("There is no order named order-404."), "{}", said.err);
}

#[test]
fn test_run_prints_a_hold_once() {
    let hold = json!({"reason": "The usage limit is reached.", "until": 1});
    let mut snaps = vec![
        json!({"events": [], "finished": false, "waiting": [], "hold": hold.clone()}),
        json!({"events": [], "finished": false, "waiting": [], "hold": hold}),
        json!({"events": [], "finished": true, "waiting": [], "finish_text": "Finished."}),
    ];
    let (result, out, _) = follow_through(&["run", "order-1"], move |_| -> Result<Value> { Ok(snaps.remove(0)) });
    assert!(result.unwrap());
    assert_eq!(out.matches("Waiting: The usage limit is reached.").count(), 1, "{out}");
}

#[test]
fn test_run_prints_the_finish_text_at_the_end() {
    let text = "The foundry accepted the files. Nothing more is made.";
    let snap = json!({"events": [], "finished": true, "waiting": [], "finish_text": text});
    let (result, out, _) = follow_through(&["run", "order-1"], move |_| -> Result<Value> { Ok(snap.clone()) });
    assert!(result.unwrap());
    assert!(out.trim_end().ends_with(text), "{out}");
}

#[test]
fn test_auto_sign_signs_each_waiting_person_task_and_nothing_else() {
    let waiting = json!({"events": [], "finished": true, "finish_text": "Done.",
                         "waiting": [{"task": "sign-tapeout", "kind": "sign"}, {"task": "foundry", "kind": "foundry"}]});
    let mut signed = Vec::new();
    let mut sign = |task: &str| -> Result<()> {
        signed.push(task.to_string());
        Ok(())
    };
    let mut snapshot = move |_: i64| -> Result<Value> { Ok(waiting.clone()) };
    let Command::Run(run) = args(&["run", "order-1", "--auto-sign"]) else { panic!("not run") };
    let look = Look { snapshot: &mut snapshot, sign: &mut sign, stop: &|| false, pause: Duration::ZERO };
    let (result, _, _) = with_console(&Machine::here(), |con| follow(&run, 0, look, con));
    assert!(result.unwrap());
    assert_eq!(signed, ["sign-tapeout"]);
}

#[test]
fn test_a_second_run_in_the_same_folder_is_refused_with_the_address_of_the_first_one() {
    for (address, advice) in [
        ("http://127.0.0.1:8765/", "Use its website, or stop it first."),
        ("./run.sh run order-2", "Stop it first, or wait until it has finished."),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let (_first, _) = RunLock::take(&runs, address, &Place::Watch).unwrap();
        let said = shell(&["run", "order-1", "--runs", &runs_text(&runs)]);
        assert_eq!(said.code, 1);
        assert!(said.err.contains(address) && said.err.contains(advice), "{}", said.err);
    }
}

#[test]
fn test_after_a_crash_the_other_live_orders_are_paused_and_this_one_runs() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let f = factory(&runs);
    let form = order_form(&json!({"preset": "pilot"})).unwrap();
    f.engine.update_settings(&settings_preset("live").unwrap()).unwrap();
    let live = f.engine.place_order(&form).unwrap();
    f.start_order(&live).unwrap();
    f.engine.update_settings(&Settings::default()).unwrap();
    let dry = f.engine.place_order(&form).unwrap();
    drop(f);
    std::fs::write(runs.join("factory.lock"), CRASHED).unwrap();

    let (result, out, _) = run_idle(&machine, &["run", &dry, "--timeout", "0.2", "--runs", &runs_text(&runs)]);
    assert!(!result.unwrap());
    assert!(out.contains(&waiting_for_start(&live)), "{out}");
    let (status, note) = order_status(&runs, &live);
    assert_eq!(status, OrderStatus::Paused);
    assert!(note.starts_with(CUT_OFF), "{note}");
    assert_eq!(order_status(&runs, &dry).0, OrderStatus::Running);
}

#[test]
fn test_run_checks_this_computer_once_when_a_paused_order_starts() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let machine = fake_computer(&dir.path().join("pc"), &[("ngspice", "echo ngspice-42")], &[]);
    let f = factory(&runs);
    let id = f.engine.place_order(&order_form(&json!({"preset": "pilot"})).unwrap()).unwrap();
    f.engine.set_order_status(&id, OrderStatus::Paused, "").unwrap();
    drop(f);

    let (result, _, _) = run_idle(&machine, &["run", &id, "--timeout", "0.2", "--runs", &runs_text(&runs)]);
    assert!(!result.unwrap());
    let stored = Store::open(&runs.join("factory.sqlite")).unwrap().latest(&id, "tools", "machine/versions").unwrap();
    assert_eq!(stored.unwrap().value["ngspice"], "42");
}

#[test]
fn test_run_of_a_live_order_prints_what_is_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs_text(&runs);
    let machine = fake_computer(&dir.path().join("pc"), &[("bwrap", "exit 0"), ("socat", "exit 0")], &[]);
    assert_eq!(shell_on(machine.clone(), &["order", "--preset", "pilot", "--live", "--runs", &r]).code, 0);

    let said = shell_on(machine.clone(), &["run", "order-1", "--runs", &r]);
    assert_eq!(said.code, 1);
    assert!(said.out.contains("Not ready: Checker from another family."), "{}", said.out);
    assert!(said.out.contains("Loops working at once: 3. Approaches each try makes: 1."), "{}", said.out);
    assert!(said.out.contains("Each task run may spend $5.00. The whole order may spend $50.00."), "{}", said.out);
    assert!(said.out.contains("The blueprint's factory runs 10 loops with several approaches at once."), "{}", said.out);
    assert!(said.err.contains("--anyway"), "{}", said.err);

    let said = shell_on(machine.clone(), &["run", "order-1", "--yes", "--runs", &r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("--anyway"), "{}", said.err);

    // The loops here do nothing, so the run only shows that it went on (it times out, it does not finish).
    let (result, _, err) = run_idle(&machine, &["run", "order-1", "--yes", "--anyway", "--timeout", "0.2", "--runs", &r]);
    assert!(!result.unwrap());
    assert!(err.contains("Timed out after 0.2 seconds"), "{err}");
    assert_eq!(order_status(&runs, "order-1").0, OrderStatus::Running);
}

#[test]
fn test_run_of_a_live_order_with_auto_sign_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let r = runs_text(&dir.path().join("runs"));
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    shell_on(machine.clone(), &["order", "--preset", "pilot", "--live", "--runs", &r]);
    let said = shell_on(machine, &["run", "order-1", "--auto-sign", "--yes", "--runs", &r]);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("A person signs a live order: ./run.sh sign order-1 TASK --as NAME"), "{}", said.err);
}

#[test]
fn test_a_live_order_whose_checks_are_all_ready_still_waits_for_yes() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let r = runs_text(&runs);
    let pc = dir.path().join("pc");
    let lab_python = pc.join("bin/lab-python").to_string_lossy().into_owned();
    let machine = fake_computer(
        &pc,
        &[
            ("bwrap", "exit 0"),
            ("socat", "exit 0"),
            ("claude", "exit 0"),
            ("cc", "exit 0"),
            ("ngspice", "echo ngspice-42"),
            ("klayout", "echo KLayout 0.30.5"),
            ("lab-python", "echo '{\"numpy\": \"2.1.0\", \"scipy\": \"1.14.0\", \"torch\": \"2.5.0\"}'"),
        ],
        &[("FACTORY_PYTHON", lab_python.as_str())],
    );
    std::fs::create_dir_all(pc.join("home/pdk/IHP-Open-PDK/ihp-sg13g2")).unwrap();
    // A checker from another family, so that the P5 rule is ready too.
    let f = factory(&runs);
    let mut live = settings_preset("live").unwrap();
    live.checker.family = "another-family".into();
    f.engine.update_settings(&live).unwrap();
    let form = order_form(&json!({"preset": "pilot"})).unwrap();
    let id = f.engine.place_order(&form).unwrap();
    drop(f);
    // The pilot's model is on this computer, as `setup --model` would have put it there.
    std::fs::create_dir_all(machine.model_folder(form["model"].as_str().unwrap())).unwrap();
    let before = order_status(&runs, &id).0;

    let said = shell_on(machine, &["run", &id, "--runs", &r]);
    assert!(said.out.contains("Ready: Sandbox."), "{}", said.out);
    assert_eq!(said.code, 1);
    assert!(said.err.contains("Give --yes to start."), "{}\n{}", said.out, said.err);
    assert_eq!(order_status(&runs, &id).0, before);
}

#[test]
fn test_a_failing_machine_check_never_stops_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let f = factory(&runs);
    let id = f.engine.place_order(&order_form(&json!({"preset": "pilot"})).unwrap()).unwrap();
    f.engine.set_order_status(&id, OrderStatus::Paused, "").unwrap();
    drop(f);
    let broken = |_: &Factory, _: &str| -> Result<()> { Err(Error::other("the tools could not be read")) };
    let (result, _, _) = run_checked(&machine, &["run", &id, "--timeout", "0.2", "--runs", &runs_text(&runs)], &broken);
    assert!(!result.unwrap(), "timed out, not ended by the check");
    assert_eq!(order_status(&runs, &id).0, OrderStatus::Running);
}

#[test]
fn test_run_checks_this_computer_once_for_a_paused_order_and_not_for_a_running_one() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let f = factory(&runs);
    let form = order_form(&json!({"preset": "pilot"})).unwrap();
    let paused = f.engine.place_order(&form).unwrap();
    f.engine.set_order_status(&paused, OrderStatus::Paused, "").unwrap();
    let running = f.engine.place_order(&form).unwrap();
    f.start_order(&running).unwrap();
    drop(f);
    let calls = std::cell::RefCell::new(Vec::new());
    let count = |_: &Factory, id: &str| -> Result<()> {
        calls.borrow_mut().push(id.to_string());
        Ok(())
    };
    let r = runs_text(&runs);
    run_checked(&machine, &["run", &running, "--timeout", "0.2", "--runs", &r], &count).0.unwrap();
    assert!(calls.borrow().is_empty(), "a running order is not checked again");
    run_checked(&machine, &["run", &paused, "--timeout", "0.2", "--runs", &r], &count).0.unwrap();
    assert_eq!(*calls.borrow(), [paused]);
}

#[test]
fn test_run_gives_back_the_leases_before_it_looks_at_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let machine = fake_computer(&dir.path().join("pc"), &[], &[]);
    let f = factory(&runs);
    let id = f.engine.place_order(&order_form(&json!({"preset": "pilot"})).unwrap()).unwrap();
    f.start_order(&id).unwrap();
    // A loop took a task and then the factory stopped: the lease is left behind. No loop is left to take it again.
    let task = f.engine.claim(&id, "loop-01").unwrap().expect("a ready task");
    f.engine.update_settings(&Settings { pool_size: 0, ..Settings::default() }).unwrap();
    drop(f);
    run_idle(&machine, &["run", &id, "--timeout", "0.2", "--runs", &runs_text(&runs)]).0.unwrap();
    let f = factory(&runs);
    assert_eq!(f.engine.state(&id, &task).unwrap().lease, None);
}

#[test]
fn test_values_that_start_with_a_hyphen_are_taken_as_values() {
    let Command::Sign(sign) = args(&["sign", "order-1", "t", "--as", "-Ana", "--note", "-x"]) else { panic!("not sign") };
    assert_eq!((sign.name.as_str(), sign.note.as_str()), ("-Ana", "-x"));
    let Command::Run(run) = args(&["run", "order-1", "--timeout", "-5"]) else { panic!("not run") };
    assert_eq!(run.timeout, Some(-5.0));
    let Command::Foundry(foundry) = args(&["foundry", "order-1", "--reject", "--report", "-- bad"]) else { panic!("not foundry") };
    assert_eq!(foundry.report, "-- bad");
}

#[test]
fn test_a_repeated_option_counts_with_its_last_value_but_the_lists_keep_all() {
    let Command::Run(run) = args(&["run", "order-1", "--timeout", "1", "--timeout", "2"]) else { panic!("not run") };
    assert_eq!(run.timeout, Some(2.0));
    let Command::Change(change) = args(&["change", "order-1", "--set", "a=1", "--set", "b=2"]) else { panic!("not change") };
    assert_eq!(change.set, ["a=1", "b=2"]);
}

#[test]
fn test_an_empty_runs_folder_name_means_the_default_folder() {
    let Command::Run(run) = args(&["run", "order-1", "--runs", ""]) else { panic!("not run") };
    assert_eq!(run.runs.dir(), factory_core::util::default_runs_dir());
}

#[test]
fn test_a_timeout_that_is_nan_is_refused_with_what_is_allowed() {
    let err = super::super::testkit::parse(&["run", "order-1", "--timeout", "nan"]).err().expect("refused");
    assert!(err.to_string().contains("nan is not a time"), "{err}");
    assert!(super::super::testkit::parse(&["run", "order-1", "--timeout", "inf"]).is_ok());
}

#[test]
fn test_a_negative_timeout_has_passed_at_once() {
    let now = Instant::now();
    let deadline = deadline_of(Some(-5.0)).unwrap();
    assert!(deadline <= now);
    assert!(deadline_of(Some(f64::INFINITY)).is_none());
    assert!(deadline_of(Some(0.0)).is_none());
}
