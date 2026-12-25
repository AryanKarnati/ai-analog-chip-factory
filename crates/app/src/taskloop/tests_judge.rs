//! The judge's rules, each with a test that a break in it would fail: the repair and the decision test every approach again,
//! a refused post is a finding, a cancelled test says nothing, an unavailable maker expires only the approaches not yet
//! tested, the closing council reads 40 numbers, a ruler file is taken from outputs/ only, and a red team needs a pass.

use super::testkit::{
    Env, Hook, LOOP, Scripted, answer, answered, council, council_that, env_with, fast_forward, job_for, journal_of, loop_for,
    loop_with, new_order, ok, outcomes, run_task, status, take, verdict, wrong,
};
use super::files;
use super::{Approach, Inputs, RunTests, Runner, TaskLoop};
use factory_agents::machine::Machine;
use factory_agents::testrun::{Bench, Files, Part};
use factory_core::contracts::{AgentBackend, AgentCall, AgentResult, InputsInfo, Status, TaskDef, TestOutcome};
use factory_core::store::Find;
use factory_core::util::sha256_file;
use factory_guard::Guard;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// A task whose oracle is not judgment, with no dependency that the tests need.
const TASK: &str = "trace-ops";
/// The task that always sits its closing council.
const CLOSING: &str = "predict-lock";
const JUDGED: &str = "survey-prior";
const SEALED_TEXT: &str = "A sealed prompt that is long enough to be found, and no maker may read it.";

// ───────────────────────── helpers ─────────────────────────

/// One run that the tester was asked for: the approach folder it tested.
#[derive(Clone)]
struct Run {
    approach: PathBuf,
}

/// A test runner that records each run and answers by the hook (the nth run from 1); None answers a pass.
struct Tester {
    runs: Mutex<Vec<Run>>,
    answer: Box<dyn Fn(usize) -> Option<TestOutcome> + Send + Sync>,
}
impl RunTests for Tester {
    fn run(&self, _bench: &Bench, _parts: &[Part], approach_dir: &Path, _answer: &Value, _base_dir: &Path,
           _verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
        let n = {
            let mut runs = self.runs.lock();
            runs.push(Run { approach: approach_dir.into() });
            runs.len()
        };
        (self.answer)(n).unwrap_or_else(passing)
    }
    fn check(&self, bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> {
        Runner.check(bench, parts, base_dir)
    }
}
fn tester(answer: impl Fn(usize) -> Option<TestOutcome> + Send + Sync + 'static) -> Arc<Tester> {
    Arc::new(Tester { runs: Mutex::default(), answer: Box::new(answer) })
}
fn passing() -> TestOutcome {
    TestOutcome { passed: true, ..TestOutcome::default() }
}
fn failing(case: &str) -> TestOutcome {
    TestOutcome { passed: false, case: Some(case.into()), ..TestOutcome::default() }
}
fn fault(text: &str) -> TestOutcome {
    TestOutcome { passed: false, fault: Some(text.into()), ..TestOutcome::default() }
}
/// How many runs tested the approach with this index.
fn runs_of(t: &Tester, index: usize) -> usize {
    let folder = format!("approach-{index}");
    t.runs.lock().iter().filter(|r| r.approach.file_name().is_some_and(|n| n == folder.as_str())).count()
}
fn try_of(call: &AgentCall) -> i64 {
    call.meta.get("try").and_then(Value::as_i64).unwrap_or(0)
}
fn approach_of(call: &AgentCall) -> i64 {
    call.meta.get("approach").and_then(Value::as_i64).unwrap_or(0)
}
/// A maker answer that asks the council a question.
fn asking(question: &str, options: &[&str]) -> AgentResult {
    let mut data = answer(1);
    data["decision_needed"] = json!({"question": question, "options": options});
    answered(data)
}
/// An agent service that could not work.
fn unavailable() -> AgentResult {
    AgentResult { unavailable: true, error: Some("The agent service is down.".into()), ..AgentResult::default() }
}
/// The stored attempts of a task, as (role, approach, outcome, summary).
fn attempts_of(env: &Env, oid: &str, tid: &str) -> Vec<(String, i64, String, String)> {
    env.store().attempts(oid, Some(tid)).unwrap().into_iter()
        .map(|a| (a.role, a.approach, a.outcome, a.summary)).collect()
}
fn texts(env: &Env, oid: &str, tid: &str) -> Vec<String> {
    journal_of(env, oid, tid).iter().map(|v| v["text"].as_str().unwrap_or_default().to_string()).collect()
}
fn closing_question(env: &Env, oid: &str) -> String {
    let council = env.eng.task_def(oid, CLOSING).unwrap().council.unwrap_or_default();
    format!("The result passed its test. The blueprint says: {council} What do you recommend?")
}
/// An approach that won the test, with this answer.
fn winner_with(folder: &Path, answer: Value) -> Approach {
    let mut winner = Approach::new(0, folder);
    winner.answer = Some(answer);
    winner.summary = "s".into();
    winner
}
fn inputs_at(folder: &Path) -> Inputs {
    for sub in ["inputs", "tools"] {
        fs::create_dir_all(folder.join(sub)).unwrap();
    }
    Inputs { n: 1, folder: folder.into(), info: InputsInfo::default(), tools_index: json!({}), expected: IndexMap::new(),
             cases: Vec::new(), hint: None, rerun: None, decisions: Vec::new(), sealed: Files::new(), repairs: 0 }
}
/// Every file under a folder, by relative path, with its bytes.
fn contents(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    files::walk(folder, &|_: &Path| true).into_iter()
        .filter(|p| p.is_file())
        .map(|p| (p.strip_prefix(folder).unwrap().to_string_lossy().into_owned(), fs::read(&p).unwrap()))
        .collect()
}
/// The first blueprint task that uses a ruler it does not build (the ruler may not be changed by this task).
fn ready_ruler_not_built(env: &Env) -> (TaskDef, String) {
    for raw in env.eng.blueprint.raw["tasks"].as_array().unwrap() {
        let task = TaskDef::from_value(raw).unwrap();
        for name in &task.tools {
            if env.tools.is_ruler(name) && !env.tools.may_change(&task, name) && env.tools.builtin_path(name).is_some() {
                return (task.clone(), name.clone());
            }
        }
    }
    panic!("the blueprint has no ready ruler a task only uses");
}

/// A red team that answers by its own hook (the scripted agents cover the maker and the checker).
struct Routed {
    inner: Arc<Scripted>,
    hook: Hook,
}
impl AgentBackend for Routed {
    fn name(&self) -> &str {
        "routed"
    }
    fn family(&self) -> &str {
        "dryrun"
    }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        if call.role == "redteam" {
            if let Some(result) = (self.hook)(call) {
                return result;
            }
        }
        self.inner.run(call, on_event)
    }
}

/// A runner that cancels every run of the loop while it tests (the cancel of a stopped run), then gives `outcome`.
struct CancelInTest {
    tl: OnceLock<Weak<TaskLoop>>,
    outcome: TestOutcome,
}
impl RunTests for CancelInTest {
    fn run(&self, _bench: &Bench, _parts: &[Part], _approach_dir: &Path, _answer: &Value, _base_dir: &Path,
           _verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
        if let Some(tl) = self.tl.get().and_then(Weak::upgrade) {
            tl.cancel_all();
        }
        self.outcome.clone()
    }
    fn check(&self, bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> {
        Runner.check(bench, parts, base_dir)
    }
}

// ───────────────────────── the repairs and the decisions test every approach again ─────────────────────────

#[test]
fn test_after_a_repair_every_approach_is_tested_again_not_only_the_faulty_one() {
    // approach 0 fails its test, then approach 1 breaks it: the checker repairs the test, and both are tested with it
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let t = tester(|n| match n {
        1 => Some(failing("the first approach fails")),
        2 => Some(fault("the test broke")),
        _ => None,
    });
    let agents = Arc::new(Scripted::new(&env));
    run_task(&env, &oid, &loop_for(&env, &agents).with_tester(t.clone()), TASK);
    assert_eq!(status(&env, &oid, TASK), Status::Done);
    assert_eq!(runs_of(&t, 0), 2, "approach 0 is tested again with the repaired test");
    assert_eq!(runs_of(&t, 1), 2, "approach 1 is tested again with the repaired test");
}

#[test]
fn test_after_a_decision_every_approach_is_tested_again_not_only_the_one_that_asked() {
    // approach 0 fails first; approach 1 asks the council once. The decision gives a new test, and both are tested with it.
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let asked = AtomicUsize::new(0);
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        (approach_of(call) == 1 && asked.fetch_add(1, Ordering::SeqCst) == 0)
            .then(|| asking("Which way?", &["go left", "go right"]))
    }));
    let t = tester(|n| (n == 1).then(|| failing("the first approach fails")));
    let tl = loop_with(&env, &agents, council("go left")).with_tester(t.clone());
    run_task(&env, &oid, &tl, TASK);
    assert_eq!(status(&env, &oid, TASK), Status::Done);
    assert_eq!(runs_of(&t, 0), 2, "approach 0 is tested again against the decision");
    assert_eq!(runs_of(&t, 1), 1, "approach 1 is tested once, after the decision");
}

// ───────────────────────── an unavailable maker expires only the approaches not yet tested ─────────────────────────

#[test]
fn test_an_unavailable_maker_expires_only_the_approaches_not_yet_tested() {
    let env = env_with(|s| {
        s.approaches = 2;
        s.approaches_in_turn = true;
    }, |_| {});
    let oid = new_order(&env);
    let t = tester(|n| (n == 1).then(|| failing("the first approach fails")));
    let agents = Arc::new(Scripted::new(&env).maker(|call| (approach_of(call) == 1).then(unavailable)));
    let tl = loop_for(&env, &agents).with_tester(t);
    take(&env, &oid, TASK);
    tl.run(&oid, TASK, LOOP);
    let made = attempts_of(&env, &oid, TASK);
    let first = made.iter().find(|a| a.0 == "maker" && a.1 == 0).expect("approach 0 has an attempt");
    let second = made.iter().find(|a| a.0 == "maker" && a.1 == 1).expect("approach 1 has an attempt");
    assert_eq!(first.2, "fail", "a tested approach keeps its result");
    assert_eq!(first.3, "the first approach fails", "and its case");
    assert_eq!(second.2, "expired", "the approach whose maker was away is expired");
}

// ───────────────────────── a refused post is a finding, not a test case ─────────────────────────

#[test]
fn test_post_value_error_is_a_failed_try_with_the_error_as_its_case() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    fast_forward(&env, &oid, "seal-tests");
    // the first answer seals nothing, so the engine refuses it; the second seals an items file and is posted
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        if try_of(call) == 1 {
            let mut data = answer(1);
            data["seal"] = json!([]);
            return Some(answered(data));
        }
        let items = json!([SEALED_TEXT, format!("{SEALED_TEXT} Another one.")]);
        fs::write(call.workdir.join("items.json"), items.to_string()).unwrap();
        let mut data = answer(1);
        data["seal"] = json!([{"file": "items.json"}]);
        Some(answered(data))
    }));
    let tl = loop_for(&env, &agents).with_tester(tester(|_| None));
    run_task(&env, &oid, &tl, "seal-tests");        // the refused try ends; the next one posts
    if status(&env, &oid, "seal-tests") != Status::Done {
        run_task(&env, &oid, &tl, "seal-tests");
    }
    assert_eq!(status(&env, &oid, "seal-tests"), Status::Done);
    assert_eq!(env.eng.state(&oid, "seal-tests").unwrap().tries, 2);
    let prefix = "seal-tests/case/";
    assert!(env.store().entries(&oid, "tests", Find { prefix: Some(prefix), ..Find::default() }).unwrap().is_empty(),
            "a refused post is a finding, not a test case");
    assert!(texts(&env, &oid, "seal-tests").iter().any(|t| t.contains("seals no test items")),
            "the engine's refusal is the journal's finding");
}

// ───────────────────────── the attempts of a cancelled test say nothing ─────────────────────────

#[test]
fn test_a_test_cancelled_while_it_runs_is_no_failed_try_and_no_finding() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let hook = Arc::new(CancelInTest { tl: OnceLock::new(), outcome: failing("The test broke.") });
    let tl = Arc::new(loop_for(&env, &Arc::new(Scripted::new(&env))).with_tester(hook.clone()));
    let _ = hook.tl.set(Arc::downgrade(&tl));
    take(&env, &oid, TASK);
    tl.run(&oid, TASK, LOOP);
    assert_ne!(env.eng.state(&oid, TASK).unwrap().last_outcome.as_deref(), Some("fail"), "no try failed");
    assert!(!outcomes(&env, &oid, TASK).iter().any(|(_, o)| o == "fail"), "no attempt failed");
    assert!(journal_of(&env, &oid, TASK).is_empty(), "nothing is journaled");
}

/// A test runner whose check is cancelled while it runs (the cancel of a stopped run); the check says no problem.
struct CancelAtCheck;
impl RunTests for CancelAtCheck {
    fn check(&self, bench: &Bench, _parts: &[Part], _base_dir: &Path) -> Vec<String> {
        if let Some(cancel) = &bench.cancel {
            cancel.set();
        }
        Vec::new()
    }
}

#[test]
fn test_a_cancel_during_a_checker_call_closes_its_attempt_as_expired() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_tester(Arc::new(CancelAtCheck));
    take(&env, &oid, TASK);
    tl.run(&oid, TASK, LOOP);
    let attempts = outcomes(&env, &oid, TASK);
    assert!(attempts.iter().any(|(role, _)| role == "checker"), "the checker was called: {attempts:?}");
    assert!(attempts.iter().any(|(role, o)| role == "checker" && o == "expired"), "its attempt is closed: {attempts:?}");
    assert!(!attempts.iter().any(|(_, o)| o == "running"), "no attempt is left running: {attempts:?}");
}

#[test]
fn test_a_cancel_inside_the_checker_call_leaves_no_attempt_running() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).checker(|call| {
        if let Some(cancel) = &call.cancel {
            cancel.set();
        }
        None
    }));
    let tl = loop_for(&env, &agents);
    take(&env, &oid, TASK);
    tl.run(&oid, TASK, LOOP);
    assert_eq!(agents.role_calls("checker").len(), 1, "the checker was called once");
    let attempts = outcomes(&env, &oid, TASK);
    assert!(!attempts.iter().any(|(_, o)| o == "running"), "no attempt is left running: {attempts:?}");
}

#[test]
fn test_a_cancel_during_a_red_team_call_closes_its_attempt_as_expired() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let hook: Hook = Box::new(|call: &AgentCall| {
        if let Some(cancel) = &call.cancel {
            cancel.set();
        }
        Some(answered(json!({"pass": true, "findings": ["checked"], "case": ""})))
    });
    let routed = Arc::new(Routed { inner: Arc::new(Scripted::new(&env)), hook });
    let agents: Arc<dyn AgentBackend> = routed;
    let tl = TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                           Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council("more budget"))
        .with_tester(tester(|_| None));
    take(&env, &oid, JUDGED);
    tl.run(&oid, JUDGED, LOOP);
    let attempts = outcomes(&env, &oid, JUDGED);
    assert!(attempts.iter().any(|(role, o)| role == "redteam" && o == "expired"), "its attempt is closed: {attempts:?}");
    assert!(!attempts.iter().any(|(_, o)| o == "running"), "no attempt is left running: {attempts:?}");
    assert_ne!(status(&env, &oid, JUDGED), Status::Done, "a cancelled red team passes nothing");
}

// ───────────────────────── after a decision the attempt from before it is closed ─────────────────────────

#[test]
fn test_the_attempt_from_before_a_decision_is_closed() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let asked = AtomicUsize::new(0);
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        (try_of(call) == 1 && asked.fetch_add(1, Ordering::SeqCst) == 0).then(|| asking("Which way?", &["go left", "go right"]))
    }));
    let tl = loop_with(&env, &agents, council("go left")).with_tester(tester(|_| None));
    run_task(&env, &oid, &tl, TASK);
    assert_eq!(status(&env, &oid, TASK), Status::Done);
    let made = attempts_of(&env, &oid, TASK);
    assert!(made.iter().any(|a| a.0 == "maker" && a.3.contains("Asked the council")),
            "the attempt that asked is closed with the decision as its summary");
    let open = env.store().attempts(&oid, Some(TASK)).unwrap().into_iter().filter(|a| a.ended_at.is_none()).count();
    assert_eq!(open, 0, "every attempt is closed");
}

// ───────────────────────── the closing council parks the order and closes the maker attempts ─────────────────────────

#[test]
fn test_a_closing_council_that_cannot_decide_closes_the_maker_attempts() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    fast_forward(&env, &oid, CLOSING);
    let fake = council_that(None, &[]);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone()).with_tester(tester(|_| None));
    run_task(&env, &oid, &tl, CLOSING);
    assert!(!fake.asked.lock().is_empty(), "the closing council sits");
    let open = env.store().attempts(&oid, Some(CLOSING)).unwrap().into_iter().filter(|a| a.ended_at.is_none()).count();
    assert_eq!(open, 0, "the maker attempts are closed when the council stops the run");
}

// ───────────────────────── the closing council reads at most 40 numbers ─────────────────────────

#[test]
fn test_the_closing_council_reads_at_most_forty_numbers() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let fake = council_that(Some("recommend tapeout"), &[]);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone());
    let job = job_for(&tl, &oid, CLOSING);
    let numbers: Vec<Value> = (0..50).map(|i| json!({"name": format!("num-{i:03}"), "value": i})).collect();
    let winner = winner_with(env.dir.path(), json!({"numbers": numbers}));
    assert!(ok(tl.closed_by_council(&job, &winner, false)));
    let asked = fake.asked.lock();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].context.contains("num-039"), "the 40th number is read");
    assert!(!asked[0].context.contains("num-040"), "the council reads no more than 40 numbers");
}

// ───────────────────────── a ruler file is taken only from outputs/ ─────────────────────────

#[test]
fn test_a_ruler_file_outside_outputs_is_not_put_to_the_council() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let (task, name) = ready_ruler_not_built(&env);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    let mut inp = inputs_at(&folder);
    let mat = env.tools.materialize(&oid, env.store(), &folder.join("tools"), &task.tools).unwrap();
    inp.tools_index = mat.index;
    inp.expected = mat.expected;
    let mut ap = Approach::new(0, folder.join("approach-0"));
    fs::create_dir_all(ap.folder.join("outputs")).unwrap();
    fs::write(ap.folder.join("new_ruler.py"), "print('new')\n").unwrap();
    let item = json!({"name": name, "file": "new_ruler.py", "description": "it counts more"});
    ap.answer = Some(json!({"summary": "s", "tools": [item]}));
    let council = council("accept the change");
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), council.clone());
    let job = job_for(&tl, &oid, &task.id);
    ok(tl.ruler_changes(&job, &mut inp, &mut ap));
    assert!(council.asked.lock().is_empty(), "a file outside outputs/ is never a change");
    assert!(texts(&env, &oid, &task.id).iter().any(|t| t.contains("with no file under outputs")));
}

// ───────────────────────── an accepted ruler change reaches the approach folders' tools ─────────────────────────

#[test]
fn test_an_accepted_ruler_change_is_written_into_every_approach_folder() {
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let (task, name) = ready_ruler_not_built(&env);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    let mut inp = inputs_at(&folder);
    let mat = env.tools.materialize(&oid, env.store(), &folder.join("tools"), &task.tools).unwrap();
    inp.tools_index = mat.index.clone();
    inp.expected = mat.expected.clone();
    let mut ap = Approach::new(0, folder.join("approach-0"));
    fs::create_dir_all(ap.folder.join("outputs")).unwrap();
    // the approach folder holds the tools as they were before the change
    env.tools.materialize(&oid, env.store(), &ap.folder.join("tools"), &task.tools).unwrap();
    fs::write(ap.folder.join("outputs/new_ruler.py"), "print('new')\n").unwrap();
    let item = json!({"name": name, "file": "outputs/new_ruler.py", "description": "it counts more"});
    ap.answer = Some(json!({"summary": "s", "tools": [item]}));
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), council("accept the change"));
    let job = job_for(&tl, &oid, &task.id);
    ok(tl.ruler_changes(&job, &mut inp, &mut ap));
    let stored = env.store().latest(&oid, "tools", &name).unwrap().unwrap().value;
    assert_eq!(stored["sha256"], json!(sha256_file(&ap.folder.join("outputs/new_ruler.py")).unwrap()), "the change is accepted");
    let task_tools = contents(&folder.join("tools"));
    assert!(!task_tools.is_empty());
    assert_eq!(contents(&ap.folder.join("tools")), task_tools, "the approach folder's tools are the new ones too");
}

// ───────────────────────── the closing council's held result and reopen list ─────────────────────────

#[test]
fn test_a_result_posted_new_is_put_to_the_closing_council_even_after_a_recommendation() {
    // a held result keeps a recommendation without asking again; a result posted new is asked about again
    let env = env_with(|_| {}, |_| {});
    let oid = new_order(&env);
    let fake = council_that(Some("recommend tapeout"), &[]);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone());
    let job = job_for(&tl, &oid, CLOSING);
    let winner = winner_with(env.dir.path(), json!({"numbers": []}));
    let question = closing_question(&env, &oid);
    env.eng.apply_decision(&oid, CLOSING, &json!({"question": question, "choice": "recommend tapeout", "argument": "ok"})).unwrap();
    assert!(ok(tl.closed_by_council(&job, &winner, false)));
    assert_eq!(fake.asked.lock().len(), 1, "a result posted new is put to the council");
}

// ───────────────────────── the red team's verdict needs a pass ─────────────────────────

#[test]
fn test_a_red_team_that_could_not_check_is_no_verdict() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    // the first red team could not check the claim, the second one could: the work passes, and no case is made of the first
    let hook: Hook = Box::new(move |call: &AgentCall| {
        (call.role == "redteam").then(|| {
            assert!(call.max_budget_usd.unwrap() >= 1.0, "a check is never cut short: {:?}", call.max_budget_usd);
            match seen.fetch_add(1, Ordering::SeqCst) {
                0 => answered(json!({"pass": null, "findings": ["no money left"], "case": "No failing case found."})),
                _ => verdict(true, ""),
            }
        })
    });
    let agents: Arc<dyn AgentBackend> = Arc::new(Routed { inner: Arc::new(Scripted::new(&env)), hook });
    let tl = TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                           Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council("more budget"))
        .with_tester(tester(|_| None));
    let mut st = env.eng.state(&oid, JUDGED).unwrap();
    st.spent_usd = st.cap_usd - 0.05;
    env.store().save_state(&st).unwrap();
    run_task(&env, &oid, &tl, JUDGED);
    assert_eq!(status(&env, &oid, JUDGED), Status::Done);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn test_a_red_team_verdict_without_a_pass_never_passes_the_approach() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let scripted = Arc::new(Scripted::new(&env));
    let hook: Hook = Box::new(|call: &AgentCall| {
        (call.role == "redteam").then(|| answered(json!({"case": "The claim does not hold."})))
    });
    let routed = Arc::new(Routed { inner: scripted, hook });
    let agents: Arc<dyn AgentBackend> = routed;
    let tl = TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                           Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council("more budget"))
        .with_tester(tester(|_| None));
    run_task(&env, &oid, &tl, JUDGED);
    assert_ne!(status(&env, &oid, JUDGED), Status::Done, "a verdict with no pass does not pass the claim");
    assert!(outcomes(&env, &oid, JUDGED).iter().any(|(role, o)| role == "redteam" && o == "error"));
}

// ───────────────────────── a new try starts from what the last one left ─────────────────────────

#[test]
fn test_the_next_try_gets_what_the_last_one_left() {
    let env = env_with(|s| s.max_tries = 3, |_| {});
    let oid = new_order(&env);
    let makes = Arc::new(AtomicUsize::new(0));
    let seen = makes.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |call: &AgentCall| {
        let earlier = call.workdir.join("earlier");
        let prompt = &call.prompt;
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert!(!earlier.exists() && !prompt.contains("YOUR LAST TRY"), "the first try has nothing before it");
                fs::create_dir_all(call.workdir.join("outputs")).unwrap();
                fs::write(call.workdir.join("outputs").join("plan.txt"), "half right").unwrap();
                Some(wrong())
            }
            1 => {
                assert_eq!(fs::read_to_string(earlier.join("outputs").join("plan.txt")).unwrap(), "half right");
                assert!(earlier.join("answer.json").is_file());
                assert!(prompt.contains("YOUR LAST TRY IS IN earlier/"));
                assert!(!call.workdir.join("outputs").join("plan.txt").exists(), "nothing is posted that the maker did not take");
                Some(AgentResult { ok: false, error: Some("timed out after 3600 s".into()), ..AgentResult::default() })
            }
            // the second try left nothing in outputs/, so the third one gets the first one's work
            _ => {
                assert_eq!(fs::read_to_string(earlier.join("outputs").join("plan.txt")).unwrap(), "half right");
                None
            }
        }
    }));
    run_task(&env, &oid, &loop_for(&env, &agents), TASK);
    assert_eq!(makes.load(Ordering::SeqCst), 3);
    assert_eq!(status(&env, &oid, TASK), Status::Done);
}

#[test]
fn test_a_try_that_was_cut_short_hands_on_the_answer_it_had_been_handed() {
    let env = env_with(|s| s.max_tries = 3, |_| {});
    let oid = new_order(&env);
    let makes = Arc::new(AtomicUsize::new(0));
    let seen = makes.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |call: &AgentCall| {
        let write = |text: &str| {
            fs::create_dir_all(call.workdir.join("outputs")).unwrap();
            fs::write(call.workdir.join("outputs").join("plan.txt"), text).unwrap();
        };
        match seen.fetch_add(1, Ordering::SeqCst) {
            0 => {
                write("half right");
                Some(wrong())
            }
            1 => {
                write("nearly right");
                Some(AgentResult { ok: false, error: Some("timed out after 3600 s".into()), ..AgentResult::default() })
            }
            _ => {
                let earlier = call.workdir.join("earlier");
                assert_eq!(fs::read_to_string(earlier.join("outputs").join("plan.txt")).unwrap(), "nearly right");
                assert!(earlier.join("answer.json").is_file());
                assert!(call.prompt.contains("answer.json is from the try before it, which ended like this:"));
                None
            }
        }
    }));
    run_task(&env, &oid, &loop_for(&env, &agents), TASK);
    assert_eq!(makes.load(Ordering::SeqCst), 3);
    assert_eq!(status(&env, &oid, TASK), Status::Done);
}

#[test]
fn test_work_that_broke_a_rule_is_never_handed_on() {
    let env = env_with(|s| s.max_tries = 3, |_| {});
    let oid = new_order(&env);
    let makes = Arc::new(AtomicUsize::new(0));
    let (seen, store, order) = (makes.clone(), env.eng.store.clone(), oid.clone());
    let agents = Arc::new(Scripted::new(&env).maker(move |call: &AgentCall| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            fs::create_dir_all(call.workdir.join("outputs")).unwrap();
            fs::write(call.workdir.join("outputs").join("x.txt"), store.canaries(&order).unwrap()[0].clone()).unwrap();
            return Some(answered(answer(1)));
        }
        assert!(!call.workdir.join("earlier").exists());
        None
    }));
    run_task(&env, &oid, &loop_for(&env, &agents), TASK);
    assert!(outcomes(&env, &oid, TASK).iter().any(|(role, o)| role == "maker" && o == "void"));
    assert!(makes.load(Ordering::SeqCst) >= 2);
}
