//! The task loop's basic tests (ported from tests/test_taskloop.py, lines 139 to 516): one task through the whole loop, the
//! tests page, the cases, the council at the cap, the P5 and restart rules, the leases, the foundry and the errors that never
//! escape. Plus the approaches: all at once, in turn, and the limit of the lower inputs. Dry-run agents only.

use super::testkit::{
    LOOP, RejectOnce, Scripted, answer, answered, claim_and_run, council, drive, env, env_with, events_of, fast_forward,
    foundry_factory, job_for, journal_of, loop_for, loop_with, new_order, ok, order_status, status, try_dir, wrong,
};
use super::{CAP_CASE, CHECKER_CASE, Mark, TaskLoop, Tests};
use factory_agents::machine::Machine;
use factory_core::contracts::{
    AgentBackend, AgentCall, AgentResult, Attempt, Entry, InputsInfo, OrderStatus, Status, TaskDef,
};
use factory_core::py;
use factory_core::store::Find;
use factory_guard::Guard;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The try number of a maker or checker call, from its meta.
fn try_no(call: &AgentCall) -> i64 {
    call.meta.get("try").and_then(Value::as_i64).unwrap_or(0)
}

fn hidden_canary(env: &super::testkit::Env, oid: &str, tid: &str) -> String {
    let hidden = env.store().latest_with_hidden(oid, "tests", &format!("{tid}/hidden")).unwrap();
    hidden.map(|e| py::str_of(&e.value["canary"])).unwrap_or_default()
}

fn case_text(env: &super::testkit::Env, oid: &str, tid: &str, n: i64) -> String {
    let case = env.store().latest(oid, "tests", &format!("{tid}/case/{n}")).unwrap();
    case.map(|e| py::str_of(&e.value["case"])).unwrap_or_default()
}

/// Every file and folder under a folder, at any depth.
fn everything_under(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut open = vec![folder.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                open.push(path.clone());
            }
            found.push(path);
        }
    }
    found
}

// ───────────────────────── one task, the whole loop ─────────────────────────

#[test]
fn test_task_posts_and_unlocks_its_dependents() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.status, Status::Done);
    assert_eq!(st.result_version, 1);
    assert_eq!(st.lease, None);
    let defs = env.eng.task_defs(&oid).unwrap();
    let dependents: Vec<&TaskDef> = defs.values().filter(|d| d.needs.contains(&tid)).collect();
    assert!(!dependents.is_empty(), "the claimed task should feed at least one other task");
    let mut unlocked = Vec::new();
    for d in dependents {
        let all_posted = d.needs.iter().all(|n| env.eng.state(&oid, n).unwrap().result_version >= 1);
        let status = env.eng.state(&oid, &d.id).unwrap().status;
        if all_posted {
            assert!(matches!(status, Status::Ready | Status::Person), "{}", d.id);
            unlocked.push(d.id.clone());
        } else {
            assert_eq!(status, Status::Blocked, "{}", d.id);
        }
    }
    assert!(!unlocked.is_empty(), "at least one dependent should unlock on its own");
}

#[test]
fn test_tests_page_gets_open_and_hidden_and_the_checker_keeps_no_hidden_file() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let store = env.store();
    let open = store.latest(&oid, "tests", &format!("{tid}/open")).unwrap();
    let hidden = store.latest_with_hidden(&oid, "tests", &format!("{tid}/hidden")).unwrap();
    let open = open.expect("an open part on the tests page");
    let hidden = hidden.expect("a hidden part on the tests page");
    assert!(py::truthy(&open.value["files"]));
    assert!(hidden.hidden && py::truthy(&hidden.value["files"]));
    assert!(py::str_of(&hidden.value["canary"]).starts_with("FACTORY-CANARY-"));
    assert!(store.latest(&oid, "tests", &format!("{tid}/hidden")).unwrap().is_none(), "hidden entries are not read by default");

    let checker = try_dir(&env, &oid, &tid, 1, "checker");
    assert!(checker.join("tests").join("open").is_dir());
    assert!(!checker.join("tests").join("hidden").exists());
}

#[test]
fn test_maker_folders_never_hold_a_hidden_file_or_canary() {
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let canary = hidden_canary(&env, &oid, &tid);

    let try_1 = try_dir(&env, &oid, &tid, 1, "tasks");
    assert!(try_1.join("approach-0").is_dir() && try_1.join("approach-1").is_dir());
    for path in everything_under(&try_1) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        assert!(!name.contains("hidden"), "a hidden file reached {}", path.display());
        if path.is_file() {
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap_or_default()).into_owned();
            assert!(!text.contains(&canary), "canary in {}", path.display());
        }
    }
}

#[test]
fn test_a_failed_try_writes_cases_that_the_next_checker_receives() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|call| (try_no(call) <= 2).then(wrong)));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    assert_eq!(env.eng.state(&oid, &tid).unwrap().status, Status::Done);
    let checkers = agents.role_calls("checker");
    assert_eq!(checkers.len(), 3);
    let case1 = case_text(&env, &oid, &tid, 1);
    let case2 = case_text(&env, &oid, &tid, 2);
    assert!(case1.contains("dryrun_ok was 0"));
    assert!(checkers[1].prompt.contains(&case1));
    assert!(checkers[2].prompt.contains(&case1) && checkers[2].prompt.contains(&case2));
    let cases_file = try_dir(&env, &oid, &tid, 3, "tasks").join("approach-0").join("cases").join("cases.json");
    let written: Value = serde_json::from_str(&fs::read_to_string(cases_file).unwrap()).unwrap();
    assert_eq!(written, json!([case1, case2]));
}

// ───────────────────────── the council at the cap ─────────────────────────

#[test]
fn test_council_at_max_tries_applies_its_choice() {
    for choice in ["more budget", "park the order"] {
        let env = env_with(|s| s.max_tries = 1, |_| {});
        let oid = new_order(&env);
        let asker = council(choice);
        let agents = Arc::new(Scripted::new(&env).maker(|call| (try_no(call) == 1).then(wrong)));
        let tid = claim_and_run(&env, &oid, &loop_with(&env, &agents, asker.clone()));

        assert!(asker.asked.lock().first().is_some_and(|a| a.question.contains("failed its test 1 times")));
        let decided = env.store().council(&oid, Some(&tid)).unwrap();
        assert_eq!(decided.last().map(|c| c["choice"].clone()), Some(json!(choice)));
        let st = env.eng.state(&oid, &tid).unwrap();
        if choice == "more budget" {
            assert_eq!(st.cap_usd, 2.0 * env.settings.cap_usd);
            assert_eq!(st.status, Status::Done);
        } else {
            assert_eq!(order_status(&env, &oid), OrderStatus::Parked);
            assert_eq!(st.result_version, 0);
            assert_eq!(st.lease, None);
        }
    }
}

#[test]
fn test_checker_without_a_hidden_part_fails_the_try() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).checker(|call| {
        let folder = call.workdir.join("tests").join("open");
        let _ = fs::create_dir_all(&folder);
        let _ = fs::write(folder.join("test_open.py"), "print('{\"pass\": true}')\n");
        Some(answered(json!({"open_description": "x", "hidden_description": "y", "requests": []})))
    }));
    let tid = claim_and_run(&env, &oid, &loop_with(&env, &agents, council("park the order")));

    assert_eq!(agents.role_calls("checker").len(), 2);
    assert!(agents.role_calls("maker").is_empty());
    let cases = env.store().entries(&oid, "tests", Find { prefix: Some(&format!("{tid}/case/")), ..Find::default() }).unwrap();
    assert!(cases.is_empty(), "a checker failure is not a case");
    let finding = journal_of(&env, &oid, &tid).into_iter().find(|v| v["text"] == CHECKER_CASE);
    let finding = finding.expect("a finding for the checker failure");
    assert_eq!(finding["kind"], "finding");
    assert_eq!(order_status(&env, &oid), OrderStatus::Parked);
}

#[test]
fn test_spend_cap_used_up_fails_the_try_with_its_case() {
    let env = env();
    let oid = new_order(&env);
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    let mut st = env.store().get_state(&oid, &tid).unwrap();
    st.cap_usd = 0.0;
    env.store().save_state(&st).unwrap();
    let agents = Arc::new(Scripted::new(&env));
    let asker = council("park the order");
    loop_with(&env, &agents, asker.clone()).run(&oid, &tid, LOOP);

    assert!(agents.role_calls("maker").is_empty());
    assert!(env.store().latest(&oid, "tests", &format!("{tid}/case/1")).unwrap().is_none(),
            "a used-up cap is no test case (§5.4, round 6)");
    let journal = journal_of(&env, &oid, &tid);
    assert!(journal.iter().any(|j| j["kind"] == "finding" && j["text"] == CAP_CASE));
    assert!(!asker.asked.lock().is_empty(), "the spend cap goes to the council");
    assert_eq!(order_status(&env, &oid), OrderStatus::Parked);
}

// ───────────────────────── P5, restarts, leases ─────────────────────────

#[test]
fn test_a_maker_that_writes_a_canary_is_voided() {
    let env = env();
    let oid = new_order(&env);
    let eng = env.eng.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        if try_no(call) == 1 {
            let canary = eng.store.latest_with_hidden(&call.order_id, "tests", &format!("{}/hidden", call.task_id))
                .ok().flatten().map(|e| py::str_of(&e.value["canary"])).unwrap_or_default();
            let _ = fs::write(call.workdir.join("outputs").join("notes.txt"), format!("copied {canary}"));
        }
        None
    }));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    assert_eq!(env.eng.state(&oid, &tid).unwrap().status, Status::Done);
    let outcomes: Vec<String> = env.store().attempts(&oid, Some(&tid)).unwrap().into_iter()
        .filter(|a| a.role == "maker").map(|a| a.outcome).collect();
    assert!(outcomes.iter().any(|o| o == "void"), "{outcomes:?}");
    let texts: Vec<String> = journal_of(&env, &oid, &tid).iter().map(|j| py::str_of(&j["text"])).collect();
    assert!(texts.iter().any(|t| t.contains("P5 breach")), "{texts:?}");
}

#[test]
fn test_restart_reruns_the_try_without_counting_it() {
    let env = env();
    let oid = new_order(&env);
    let flipped = AtomicBool::new(false);
    let eng = env.eng.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        if !flipped.swap(true, Ordering::SeqCst) {
            let mut st = eng.store.get_state(&call.order_id, &call.task_id).unwrap();
            st.restart = true;
            eng.store.save_state(&st).unwrap();
        }
        None
    }));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let makers = agents.role_calls("maker");
    assert_eq!(makers.len(), 2);
    assert_eq!(makers.iter().map(try_no).collect::<Vec<_>>(), vec![1, 1]);
    assert_eq!(agents.role_calls("checker").len(), 1, "the tests still match the inputs, so they are reused");
    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.status, Status::Done);
    assert_eq!(st.tries, 1);
    assert!(!events_of(&env, &oid).iter().any(|e| e.kind == "fail"));
}

#[test]
fn test_an_input_that_moved_while_the_test_was_written_costs_no_make() {
    let env = env();
    let oid = new_order(&env);
    let flipped = AtomicBool::new(false);
    let eng = env.eng.clone();
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        if !flipped.swap(true, Ordering::SeqCst) {
            let mut st = eng.store.get_state(&call.order_id, &call.task_id).unwrap();
            st.restart = true;
            eng.store.save_state(&st).unwrap();
        }
        None
    }));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    assert_eq!(agents.role_calls("maker").len(), 1, "the try starts over before anything is made");
    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!((st.status, st.tries, st.restart), (Status::Done, 1, false));
}

#[test]
fn test_lost_lease_during_a_run_stops_quietly() {
    let env = env();
    let oid = new_order(&env);
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    let eng = env.eng.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        eng.release(&call.order_id, &call.task_id, LOOP, "Taken by another loop.").unwrap();
        Some(AgentResult { ok: false, error: Some("cancelled: the lease was lost".into()), ..AgentResult::default() })
    }));
    loop_for(&env, &agents).run(&oid, &tid, LOOP);

    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.status, Status::Ready);
    assert_eq!(st.result_version, 0);
    assert!(!events_of(&env, &oid).iter().any(|e| e.kind == "error"));
}

#[test]
fn test_a_run_without_the_lease_stops_at_its_first_heartbeat() {
    let env = env();
    let oid = new_order(&env);
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    let agents = Arc::new(Scripted::new(&env));
    loop_for(&env, &agents).run(&oid, &tid, "loop-99");

    assert_eq!(env.eng.state(&oid, &tid).unwrap().lease.as_deref(), Some(LOOP));
    assert!(agents.calls.lock().is_empty());
}

#[test]
fn test_person_tasks_are_never_claimed_or_run() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    loop_for(&env, &agents).run(&oid, "sign-access", LOOP);

    assert!(agents.calls.lock().is_empty());
    let st = env.eng.state(&oid, "sign-access").unwrap();
    assert_eq!(st.lease, None);
    assert_eq!(st.result_version, 0);
    assert_eq!(st.status, Status::Blocked, "a person task is never claimed, so no loop takes it");
}

// ───────────────────────── outside: the foundry ─────────────────────────

#[test]
fn test_a_rejected_bundle_reopens_finish_gdsii_and_the_next_one_is_accepted() {
    // The end of an order: the foundry's report becomes a test case, the layout and the signature are redone, and the
    // second bundle goes through.
    let env = env();
    let oid = new_order(&env);
    let foundry = Arc::new(RejectOnce::default());
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents).with_foundry(foundry_factory(&foundry));
    fast_forward(&env, &oid, "finish-gdsii");
    assert!(drive(&env, &oid, &tl, || events_of(&env, &oid).iter()
        .any(|e| e.kind == "foundry" && e.message.contains("rejected")), 1000));
    let case = env.store().latest(&oid, "tests", "finish-gdsii/case/1").unwrap().expect("a test case from the rejection");
    assert_eq!(case.value["case"], "The seal ring is open.");
    assert!(env.eng.state(&oid, "finish-gdsii").unwrap().stale);
    assert!(env.eng.state(&oid, "sign-tapeout").unwrap().stale);

    assert!(drive(&env, &oid, &tl, || status(&env, &oid, "foundry-accept") == Status::Done, 1000));
    let bundles = foundry.bundles.lock().clone();
    let names: Vec<String> = bundles.iter()
        .map(|b| b.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
    assert_eq!(names, vec!["bundle-1", "bundle-2"]);
    for bundle in &bundles {
        let manifest: Value = serde_json::from_str(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap();
        assert!(manifest.get("signature.json").is_some());
        assert!(manifest.as_object().is_some_and(|m| m.keys().all(|rel| bundle.join(rel).is_file())));
    }
    assert!(events_of(&env, &oid).iter().any(|e| e.kind == "foundry" && e.message.contains("accepted")));
    let outcomes: Vec<String> = env.store().attempts(&oid, None).unwrap().into_iter()
        .filter(|a| a.role == "foundry").map(|a| a.outcome).collect();
    assert_eq!(outcomes, vec!["fail", "pass"]);
    assert_eq!(env.eng.snapshot(&oid, 0).unwrap()["order"]["status"], "finished");
}

// ───────────────────────── errors never escape ─────────────────────────

/// An agent whose every call panics, as a bug in the factory would.
struct Broken;
impl AgentBackend for Broken {
    fn name(&self) -> &str {
        "broken"
    }
    fn family(&self) -> &str {
        "dryrun"
    }
    fn run(&self, _call: &AgentCall, _on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        panic!("the maker backend fell over")
    }
}

#[test]
fn test_an_unexpected_error_gives_up_the_lease_and_counts_one_error() {
    let env = env();
    let oid = new_order(&env);
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    let broken: Arc<dyn AgentBackend> = Arc::new(Broken);
    let tl = TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                           Arc::new(move |_, _| Ok(broken.clone())))
        .with_council(council("more budget"));
    tl.run(&oid, &tid, LOOP);

    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.lease, None);
    assert_eq!(st.tries, 1, "an error is not a failed try");
    assert_eq!(st.errors, 1);
}

// ───────────────────────── review round 2 (DESIGN §5.4) ─────────────────────────

#[test]
fn test_invalid_maker_answer_fails_the_try_with_its_case() {
    let cases: [(&str, Value, &str); 9] = [
        ("numbers", json!("oops"), "numbers must be a list"),
        ("numbers", json!([{"value": 1}]), "numbers[1] has no name"),
        ("numbers", json!([{"name": "dryrun_ok"}]), "numbers[1] has no value"),
        ("numbers", json!([{"name": "dryrun_ok", "value": 1, "page": 3}]), "numbers[1].page must be text"),
        ("artifacts", json!("outputs/x.txt"), "artifacts must be a list"),
        ("library", json!([{"description": "a block"}]), "library[1] has no name"),
        ("library", json!([{"name": "b", "description": "a block", "files": [{"path": "x"}]}]),
         "library[1].files[1] must be text"),
        ("requests", json!([{"kind": "money", "title": "t", "detail": "d"}]), "requests[1].kind must be one of: block, tool"),
        ("decision_needed", json!({"question": "Which?"}), "decision_needed has no options"),
    ];
    for (key, value, problem) in cases {
        let env = env();
        let oid = new_order(&env);
        let mut bad = answer(1);
        bad[key] = value;
        let agents = Arc::new(Scripted::new(&env).maker(move |call| (try_no(call) == 1).then(|| answered(bad.clone()))));
        let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

        assert!(env.store().latest(&oid, "tests", &format!("{tid}/case/1")).unwrap().is_none(),
                "an invalid answer is no test case (round 6)");
        let texts: Vec<String> = journal_of(&env, &oid, &tid).iter().map(|j| py::str_of(&j["text"])).collect();
        assert!(texts.iter().any(|t| t.contains(problem) && t.contains("not valid")), "{problem}: {texts:?}");
        let makers = agents.role_calls("maker");
        assert_eq!(makers.len(), 2, "the invalid try is failed, not retried in a hot loop");
        assert!(makers[1].prompt.lines().any(|l| l.contains(problem) && l.contains("not valid")),
                "the next maker is told why: {problem}");
        assert_eq!(env.eng.state(&oid, &tid).unwrap().status, Status::Done);
        assert_eq!(env.eng.state(&oid, &tid).unwrap().errors, 0);
    }
}

#[test]
fn test_cancel_all_stops_a_slow_dryrun_maker() {
    let mut env = env();
    env.settings.dryrun_speed = 2.0;     // a make that takes about 12 s
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| tl.run(&oid, &tid, LOOP));
        let deadline = Instant::now() + Duration::from_secs(5);
        while agents.role_calls("maker").is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!agents.role_calls("maker").is_empty(), "the maker never started");
        tl.cancel_all();
        let stop_by = Instant::now() + Duration::from_secs(10);
        while !worker.is_finished() && Instant::now() < stop_by {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(worker.is_finished(), "cancel_all did not stop the maker");
        let _ = worker.join();
    });
    let makers = agents.role_calls("maker");
    assert!(makers[0].cancel.as_ref().is_some_and(|c| c.is_set()));
}

// ───────────────────────── the approaches (this port) ─────────────────────────

/// A claimed task, its job and its read inputs, for the calls to make and the approaches.
fn claimed_for_making(env: &super::testkit::Env, tl: &TaskLoop, oid: &str) -> (String, super::Job, super::Inputs) {
    let tid = env.eng.claim(oid, LOOP).unwrap().expect("a task is ready");
    let job = job_for(tl, oid, &tid);
    let inp = ok(tl.read(&job, 1, None));
    (tid, job, inp)
}

#[test]
fn test_three_approaches_at_once_each_get_a_third_and_their_own_folder() {
    let env = env_with(|s| s.approaches = 3, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    let (tid, job, inp) = claimed_for_making(&env, &tl, &oid);
    let left = env.eng.money_left(&oid, &tid).unwrap();

    let approaches = ok(tl.make(&job, &inp, &Tests::default()));
    assert_eq!(approaches.len(), 3);
    assert!(approaches.iter().all(|ap| ap.mark != Mark::Waiting));
    let folders: HashSet<PathBuf> = (0..3).map(|i| inp.folder.join(format!("approach-{i}"))).collect();
    for folder in &folders {
        assert!(folder.join("outputs").is_dir(), "{}", folder.display());
    }
    let makers = agents.role_calls("maker");
    assert_eq!(makers.len(), 3);
    let called: HashSet<PathBuf> = makers.iter().map(|c| c.workdir.clone()).collect();
    assert_eq!(called, folders);
    for call in &makers {
        let budget = call.max_budget_usd.unwrap_or(-1.0);
        assert!((budget - left / 3.0).abs() < 1e-9, "{budget} is not a third of {left}");
    }
}

#[test]
fn test_in_turn_only_the_first_approach_is_made_and_the_others_wait() {
    let env = env_with(|s| {
        s.approaches = 3;
        s.approaches_in_turn = true;
    }, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    let (tid, job, inp) = claimed_for_making(&env, &tl, &oid);
    let left = env.eng.money_left(&oid, &tid).unwrap();

    let mut approaches = ok(tl.make(&job, &inp, &Tests::default()));
    assert_eq!(approaches.len(), 3);
    assert!(approaches[0].mark != Mark::Waiting);
    assert_eq!(approaches[1].mark, Mark::Waiting);
    assert_eq!(approaches[2].mark, Mark::Waiting);
    assert!(!inp.folder.join("approach-1").exists() && !inp.folder.join("approach-2").exists(),
            "a waiting approach has no folder yet");
    let first = agents.role_calls("maker");
    assert_eq!(first.len(), 1);
    assert!((first[0].max_budget_usd.unwrap_or(-1.0) - left / 3.0).abs() < 1e-9);

    let mut second = approaches.remove(1);
    assert!(ok(tl.make_next(&job, &inp, &Tests::default(), &mut second, 2)));
    let made = agents.role_calls("maker");
    assert_eq!(made.len(), 2);
    assert!(inp.folder.join("approach-1").is_dir());
    assert!((made[1].max_budget_usd.unwrap_or(-1.0) - left / 2.0).abs() < 1e-9);
    assert!(!inp.folder.join("approach-2").exists());
}

#[test]
fn test_make_next_without_money_returns_false_and_changes_nothing() {
    let env = env_with(|s| {
        s.approaches = 2;
        s.approaches_in_turn = true;
    }, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    let (tid, job, inp) = claimed_for_making(&env, &tl, &oid);
    let mut approaches = ok(tl.make(&job, &inp, &Tests::default()));
    let mut st = env.store().get_state(&oid, &tid).unwrap();
    st.spent_usd = st.cap_usd;
    env.store().save_state(&st).unwrap();
    let calls_before = agents.role_calls("maker").len();

    let mut waiting = approaches.remove(1);
    assert!(!ok(tl.make_next(&job, &inp, &Tests::default(), &mut waiting, 1)));
    assert_eq!(waiting.mark, Mark::Waiting);
    assert_eq!(agents.role_calls("maker").len(), calls_before);
    assert!(!inp.folder.join("approach-1").exists());
}

#[test]
fn test_two_unavailable_approaches_leave_no_attempt_open() {
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|_| Some(AgentResult {
        ok: false,
        unavailable: true,
        error: Some("the usage limit is reached".into()),
        ..AgentResult::default()
    })));
    let tl = loop_for(&env, &agents);
    let (tid, job, inp) = claimed_for_making(&env, &tl, &oid);

    match tl.make(&job, &inp, &Tests::default()) {
        Err(halt) => assert!(halt.is_unavailable(), "{halt:?}"),
        Ok(_) => panic!("two unavailable makes must hold the task"),
    }
    let makers: Vec<Attempt> = env.store().attempts(&oid, Some(&tid)).unwrap().into_iter()
        .filter(|a| a.role == "maker").collect();
    assert_eq!(makers.len(), 2);
    assert!(makers.iter().all(|a| a.outcome == "expired"), "{:?}", makers.iter().map(|a| &a.outcome).collect::<Vec<_>>());
}

#[test]
fn test_lower_entries_takes_numbers_below_the_rung_at_most_five() {
    let entry = |key: &str, value: Value, rung: Option<&str>| Entry {
        order_id: "order".into(), page: "orders".into(), key: key.into(), version: 1, value, author: "t".into(),
        rung: rung.map(Into::into), unit: None, attempt_id: None, inputs: Vec::new(), hidden: false, created_at: 0.0, id: None,
    };
    let mut entries = vec![
        entry("t/ref-ok", json!(1.0), Some("ref")),
        entry("t/flag", json!(true), Some("guess")),
        entry("t/layout", json!(2), Some("layout")),
        entry("t/unrated", json!(3), None),
        entry("t/text", json!("x"), Some("guess")),
    ];
    entries.extend((0..7).map(|i| entry(&format!("t/g{i}"), json!(i), Some("guess"))));
    let info = InputsInfo { entries, ..InputsInfo::default() };

    let model = TaskDef { rung: Some("model".into()), ..TaskDef::default() };
    let got = super::read::lower_entries(&model, &info);
    let keys: Vec<&str> = got.iter().map(|e| e["key"].as_str().unwrap_or_default()).collect();
    assert_eq!(keys, vec!["t/ref-ok", "t/g0", "t/g1", "t/g2", "t/g3"]);
    assert_eq!(got[0]["rung"], "ref");

    let lowest = TaskDef { rung: Some("ref".into()), ..TaskDef::default() };
    assert!(super::read::lower_entries(&lowest, &info).is_empty());
}
