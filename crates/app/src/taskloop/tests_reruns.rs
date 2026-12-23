//! The reruns, the checker's and the maker's rules, the red team, and the post: tests/test_taskloop.py lines 1061 to 1760, on the
//! task loop's test kit. Where Python replaced a function of the test runner, `Tester` takes its place; where Python replaced a
//! method of the engine or the machine, the state that method reads is made for real. Also the tests of approaches made one
//! after another (settings approaches_in_turn).

use super::files;
use super::testkit::{
    self, Env, Hook, LOOP, Scripted, answer, answered, claim_and_run, council, drive, env_with, fast_forward, journal_of, job_for, loop_for,
    loop_with, move_number, new_order, ok, outcomes, rerun_env, run_task, sign_waiting, status, stream, tool_use, try_dir, verdict,
    wrong,
};
use super::judge::whole;
use super::{Approach, Inputs, Mark, RunTests, Runner, TaskLoop, Tests};
use factory_agents::backends::dryrun::DryRunBackend;
use factory_agents::council::Decide;
use factory_agents::machine::Machine;
use factory_agents::testrun::{Bench, Files, Part};
use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, Attempt, Entry, InputsInfo, Status, TestOutcome};
use factory_core::py;
use factory_core::store::{Find, Put};
use factory_core::util::sha256_hex;
use factory_guard::Guard;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

const JUDGED: &str = "survey-prior";
const CHECKER_CASE: &str = "The checker did not write a runnable test.";
const BREACH: &str = "P5 breach: a maker reached a hidden test.";
const P8_BREACH: &str = "P8 breach: a maker reached the factory's controls.";
const P8_RED_BREACH: &str = "P8 breach: a red team reached the factory's controls.";
const NO_VERDICT: &str = "The red team gave no verdict.";
const LEFT: &str = "You left the test as it was. Cover what is new, or say in unchanged_because why the test already covers it.";
const SEALED_ITEM: &str = "A sealed prompt that is long enough to be found, and no maker may read it.";

// ───────────────────────── helpers ─────────────────────────

/// One run that the tester was asked for: the folders it read and the answer it tested.
#[derive(Clone)]
struct Run {
    base: PathBuf,
    approach: PathBuf,
    answer: Value,
}

/// Gives the outcome of the nth run (from 1), or None for the real runner.
type Answer = Box<dyn Fn(usize, &Value) -> Option<TestOutcome> + Send + Sync>;

/// A test runner that records what it was given and may answer for the real one (what Python monkeypatched in testrun).
struct Tester {
    runs: Mutex<Vec<Run>>,
    /// the checks of a checker's test, last one first (`pop`): None when the real check runs
    checks: Mutex<Vec<Vec<String>>>,
    answer: Answer,
}
impl RunTests for Tester {
    fn run(&self, bench: &Bench, parts: &[Part], approach_dir: &Path, answer: &Value, base_dir: &Path,
           verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
        let n = {
            let mut runs = self.runs.lock();
            runs.push(Run { base: base_dir.into(), approach: approach_dir.into(), answer: answer.clone() });
            runs.len()
        };
        match (self.answer)(n, answer) {
            Some(outcome) => outcome,
            None => Runner.run(bench, parts, approach_dir, answer, base_dir, verify),
        }
    }
    fn check(&self, bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> {
        let next = self.checks.lock().pop();
        next.unwrap_or_else(|| Runner.check(bench, parts, base_dir))
    }
}

fn tester(answer: impl Fn(usize, &Value) -> Option<TestOutcome> + Send + Sync + 'static) -> Arc<Tester> {
    Arc::new(Tester { runs: Mutex::default(), checks: Mutex::default(), answer: Box::new(answer) })
}
/// A tester that only records.
fn recording() -> Arc<Tester> {
    tester(|_, _| None)
}
fn fault(text: &str) -> TestOutcome {
    TestOutcome { passed: false, fault: Some(text.into()), ..TestOutcome::default() }
}
fn passing() -> TestOutcome {
    TestOutcome { passed: true, ..TestOutcome::default() }
}

/// Scripted agents whose red team answers by its own hook (the scripted hooks cover the maker and the checker).
struct Routed {
    inner: Arc<Scripted>,
    red: Mutex<Vec<AgentCall>>,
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
            self.red.lock().push(call.clone());
            if let Some(result) = (self.hook)(call) {
                return result;
            }
        }
        self.inner.run(call, on_event)
    }
}

/// A task loop whose agents are `routed`, with this council.
fn red_loop(env: &Env, routed: &Arc<Routed>, council: Arc<dyn Decide>) -> TaskLoop {
    let agents: Arc<dyn AgentBackend> = routed.clone();
    TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                  Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council)
}

fn judged_env(max_tries: i64) -> (Env, String) {
    let env = env_with(|s| s.max_tries = max_tries, |_| {});
    let oid = new_order(&env);
    (env, oid)
}

fn seq(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(role, out)| (role.to_string(), out.to_string())).collect()
}
fn has_outcome(env: &Env, oid: &str, tid: &str, role: &str, outcome: &str) -> bool {
    outcomes(env, oid, tid).contains(&(role.to_string(), outcome.to_string()))
}
/// The text of every journal entry of the task.
fn texts(env: &Env, oid: &str, tid: &str) -> Vec<String> {
    journal_of(env, oid, tid).iter().map(|v| v["text"].as_str().unwrap_or_default().to_string()).collect()
}
fn messages(env: &Env, oid: &str) -> Vec<String> {
    testkit::events_of(env, oid).into_iter().map(|e| e.message).collect()
}
fn latest(env: &Env, oid: &str, page: &str, key: &str) -> Entry {
    env.store().latest(oid, page, key).unwrap().unwrap()
}
fn under(env: &Env, oid: &str, page: &str, prefix: &str) -> Vec<Entry> {
    env.store().entries(oid, page, Find { prefix: Some(prefix), ..Find::default() }).unwrap()
}
/// The relative paths of every file under a folder.
fn files_under(folder: &Path) -> BTreeSet<String> {
    files::walk(folder, &|_: &Path| true).iter().filter_map(|p| p.strip_prefix(folder).ok())
        .map(|p| p.to_string_lossy().into_owned()).collect()
}
fn names(found: &Files) -> BTreeSet<String> {
    found.keys().cloned().collect()
}
fn inputs_at(folder: &Path, rerun: Option<Value>) -> Inputs {
    Inputs { n: 1, folder: folder.into(), info: InputsInfo::default(), tools_index: json!({}), expected: IndexMap::new(),
             cases: Vec::new(), hint: None, rerun, decisions: Vec::new(), sealed: Files::new(), repairs: 0 }
}
/// The hidden items of a seal-tests post, as the engine stores them: what `sealed_items` reads. The split of a real post is
/// a seeded draw (its hidden share is at most 0.9), so the item is put in the hidden part here.
fn sealed_state(env: &Env, oid: &str, item: &str) {
    let value = json!({"items": [item], "seed": 1, "hidden_share": 0.9, "count": 1});
    env.store().put_entry(oid, "tests", "seal-tests/sealed/items", &value, Put { hidden: true, ..Put::by("factory") }).unwrap();
}
/// The test files under a checker's tests folder, by relative path, without every made.py (Python keeps the files whose name is
/// not made.py).
fn checker_test_files(root: &Path) -> Files {
    let mut found = Files::new();
    for p in files::walk(root, &|p: &Path| p.extension().is_some_and(|e| e == "py")) {
        if p.file_name().is_some_and(|n| n == "made.py") {
            continue;
        }
        if let (Ok(rel), Ok(text)) = (p.strip_prefix(root), std::fs::read_to_string(&p)) {
            found.insert(rel.to_string_lossy().into_owned(), text);
        }
    }
    found
}
/// What a checker or maker call finds in its test folders: whether made.py is beside each part.
fn made_flags(call: &AgentCall) -> (bool, bool) {
    (call.workdir.join("tests/open/made.py").is_file(), call.workdir.join("tests/hidden/made.py").is_file())
}

// ───────────────────────── reruns: the earlier result first (DESIGN §5.5 U, V, W) ─────────────────────────

#[test]
fn test_a_rerun_posts_the_earlier_result_again_when_it_still_passes() {
    let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
    let before = latest(&env, &oid, "orders", "fold-weights/estimate");
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights"),
               seq(&[("checker", "pass"), ("maker", "pass"), ("checker", "pass"), ("recheck", "pass")]), "no maker was called");
    let st = env.eng.state(&oid, "fold-weights").unwrap();
    assert!(st.status == Status::Done && st.result_version == 1, "nothing that stands on it moves");
    let after = latest(&env, &oid, "orders", "fold-weights/estimate");
    assert_eq!((after.version, &after.value), (before.version, &before.value));
    assert_ne!(after.inputs, before.inputs);
    let said = "fold-weights still holds: its earlier result passed its test on the numbers as they are now.";
    assert!(messages(&env, &oid).iter().any(|m| m == said));
    // and again: the next rerun starts from the same result
    move_number(&env, &oid, "trace-ops", 6);
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights").last(), Some(&("recheck".to_string(), "pass".to_string())));
}

#[test]
fn test_a_rerun_calls_the_maker_when_the_earlier_result_fails() {
    let (env, oid, agents, tl) = rerun_env(0.0, |s| s);
    let old = latest(&env, &oid, "orders", "fold-weights/estimate").value;
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights")[2..].to_vec(),
               seq(&[("checker", "pass"), ("recheck", "fail"), ("maker", "pass")]));
    let prompt = agents.role_calls("maker").last().unwrap().prompt.clone();
    assert!(prompt.contains("it failed: The dry run says that the earlier result does not hold on the moved inputs."));
    let st = env.eng.state(&oid, "fold-weights").unwrap();
    assert!(st.tries == 1 && st.result_version == 2, "testing the earlier result is not a failed try");
    assert_ne!(latest(&env, &oid, "orders", "fold-weights/estimate").value, old);
    assert!(under(&env, &oid, "tests", "fold-weights/case/").is_empty());
}

#[test]
fn test_a_task_reopened_by_the_council_is_made_again() {
    let (env, oid, agents, tl) = rerun_env(1.0, |s| s);
    env.eng.apply_decision(&oid, "profile-ranges", &json!({"question": "It does not fit.", "choice": "fold wider",
                                                           "argument": "There is room.", "reopen": ["fold-weights"]})).unwrap();
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights")[2..].to_vec(), seq(&[("checker", "pass"), ("maker", "pass")]));
    let line = "REOPENED while profile-ranges was decided: It does not fit. fold wider There is room.";
    assert!(agents.role_calls("maker").last().unwrap().prompt.contains(line));
    assert!(agents.role_calls("checker").last().unwrap().prompt.contains(line));
}

#[test]
fn test_an_earlier_result_whose_files_are_not_the_posted_ones_is_not_used() {
    for harm in ["changed", "gone", "no answer"] {
        let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
        let approach = try_dir(&env, &oid, "fold-weights", 1, "tasks").join("approach-0");
        let made = approach.join("outputs").join("dryrun.json");
        match harm {
            "changed" => {
                let text = std::fs::read_to_string(&made).unwrap();
                std::fs::write(&made, text + " ").unwrap();
            }
            "gone" => std::fs::remove_file(&made).unwrap(),
            _ => std::fs::remove_file(approach.join("answer.json")).unwrap(),
        }
        run_task(&env, &oid, &tl, "fold-weights");
        assert_eq!(outcomes(&env, &oid, "fold-weights")[2..].to_vec(), seq(&[("checker", "pass"), ("maker", "pass")]), "{harm}");
    }
}

#[test]
fn test_an_earlier_result_does_not_ask_for_its_requests_again() {
    let mut given = answer(1);
    given["requests"] = json!([{"kind": "tool", "title": "A folding tool", "detail": "Missing."}]);
    given["journal"] = json!([{"finding": "Folding is exact.", "rerun": null}]);
    let maker = move |call: &AgentCall| (call.task_id == "fold-weights").then(|| answered(given.clone()));
    let (env, oid, _agents, tl) = rerun_env(1.0, move |s| s.maker(maker));
    let requests = env.store().entries(&oid, "requests", Find::default()).unwrap().len();
    let findings = env.store().entries(&oid, "journal", Find { author: Some("fold-weights"), ..Find::default() }).unwrap().len();
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights").last(), Some(&("recheck".to_string(), "pass".to_string())));
    assert_eq!(env.store().entries(&oid, "requests", Find::default()).unwrap().len(), requests);
    assert_eq!(env.store().entries(&oid, "journal", Find { author: Some("fold-weights"), ..Find::default() }).unwrap().len(),
               findings);
}

#[test]
fn test_the_checker_starts_from_its_earlier_test() {
    /// What one checker call found in its tests folder.
    struct Seen {
        files: Files,
        canary: String,
        told: bool,
    }
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    let checker = move |call: &AgentCall| -> Option<AgentResult> {
        if call.task_id == "fold-weights" {
            log.lock().push(Seen { files: checker_test_files(&call.workdir.join("tests")),
                                   canary: call.meta["canary"].as_str().unwrap_or_default().to_string(),
                                   told: call.prompt.contains("YOUR EARLIER TEST") });
        }
        None
    };
    let (env, oid, _agents, tl) = rerun_env(1.0, move |s| s.checker(checker));
    {
        let seen = seen.lock();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].files.is_empty() && !seen[0].told);
    }
    let stored = env.store().latest_with_hidden(&oid, "tests", "fold-weights/hidden").unwrap().unwrap().value;
    let check_tester = tester(|_, _| None);
    check_tester.checks.lock().push(vec!["The test passes with nothing made, so it tests nothing.".into()]);
    let tl = tl.with_tester(check_tester.clone());
    run_task(&env, &oid, &tl, "fold-weights");
    let seen = seen.lock();
    assert_eq!(seen.len(), 3);
    let want = BTreeSet::from(["open/test_open.py".to_string(), "hidden/test_hidden.py".to_string()]);
    for s in &seen[1..] {
        assert!(s.told && names(&s.files) == want);
    }
    assert_eq!(seen[1].files["hidden/test_hidden.py"], stored["files"]["test_hidden.py"].as_str().unwrap_or_default());
    assert!(seen.iter().all(|s| s.canary == stored["canary"].as_str().unwrap_or_default()));
}

#[test]
fn test_a_checker_that_stopped_early_does_not_pass_with_its_earlier_test() {
    let stops: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = stops.clone();
    let checker = move |call: &AgentCall| -> Option<AgentResult> {
        if call.task_id == "fold-weights" && call.meta.get("run").is_some_and(py::truthy) {
            log.lock().push(call.prompt.clone());
            return Some(AgentResult { ok: false, error: Some("out of budget".into()), ..AgentResult::default() });
        }
        None
    };
    let (env, oid, _agents, tl) = rerun_env(1.0, move |s| s.checker(checker));
    run_task(&env, &oid, &tl, "fold-weights");
    assert!(stops.lock()[1].contains("You stopped before the end: out of budget"));
    assert!(!has_outcome(&env, &oid, "fold-weights", "recheck", "pass"));
    assert!(status(&env, &oid, "fold-weights") != Status::Done);
}

#[test]
fn test_no_rerun_of_a_ruler_change_needs_a_maker() {
    let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
    let mut st = env.store().get_state(&oid, "fold-weights").unwrap();
    st.reopened = vec![json!({"by": "x", "ruler": "check-drc", "question": "", "choice": "", "argument": ""})];
    env.store().save_state(&st).unwrap();
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights").last(), Some(&("recheck".to_string(), "pass".to_string())));
}

// ───────────────────────── P5: what makers and checkers may touch (§5.5 H, R, W, Y) ─────────────────────────

#[test]
fn test_the_checker_and_the_maker_get_made_py_beside_the_tests_and_it_is_never_stored() {
    let env = testkit::env();
    let oid = new_order(&env);
    let maker_seen: Arc<Mutex<Vec<(bool, bool)>>> = Arc::default();
    let checker_seen: Arc<Mutex<Vec<(bool, bool)>>> = Arc::default();
    let (ms, cs) = (maker_seen.clone(), checker_seen.clone());
    let agents = Arc::new(Scripted::new(&env)
        .maker(move |call| {
            ms.lock().push(made_flags(call));
            None
        })
        .checker(move |call| {
            cs.lock().push(made_flags(call));
            None
        }));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    assert_eq!(*maker_seen.lock(), vec![(true, false)]);
    assert_eq!(checker_seen.lock()[0], (true, true));
    let maker_open = try_dir(&env, &oid, &tid, 1, "tasks").join("approach-0/tests/open");
    let stored = latest(&env, &oid, "tests", &format!("{tid}/open")).value["files"].clone();
    let stored_names: BTreeSet<String> = stored.as_object().unwrap().keys().cloned().collect();
    let mut want = stored_names.clone();
    want.insert("made.py".into());
    assert_eq!(files_under(&maker_open), want);
    assert!(!stored_names.contains("made.py"), "made.py is the factory's, never a part of a test");
}

#[test]
fn test_a_maker_cannot_change_the_inputs_or_tools_that_its_test_reads() {
    let env = testkit::env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "profile-ranges");
    let tamper = |call: &AgentCall| -> Option<AgentResult> {
        for sub in ["inputs", "tools"] {
            for p in files::walk(&call.workdir.join(sub), &|_: &Path| true) {
                std::fs::remove_file(&p).unwrap();      // they are read-only, which stops a mistake but not a maker
                std::fs::write(&p, "tampered").unwrap();
            }
        }
        None
    };
    let spy = recording();
    let agents = Arc::new(Scripted::new(&env).maker(tamper));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents).with_tester(spy.clone()));
    let first = spy.runs.lock()[0].clone();
    let own = try_dir(&env, &oid, &tid, 1, "tasks");
    assert_eq!(first.base.canonicalize().unwrap(), own.canonicalize().unwrap(), "the test reads the factory's copy");
    let read_all = |dirs: &[PathBuf]| -> Vec<PathBuf> { dirs.iter().flat_map(|d| files::walk(d, &|_: &Path| true)).collect() };
    let copies = read_all(&["inputs", "tools"].map(|s| first.approach.join(s)));
    let factory_files = read_all(&["inputs", "tools"].map(|s| first.base.join(s)));
    assert!(!copies.is_empty() && !factory_files.is_empty(), "the task has inputs and tools to check");
    let text = |p: &PathBuf| std::fs::read_to_string(p).unwrap();
    assert!(copies.iter().any(|p| text(p) == "tampered"), "the maker did change its copy");
    assert!(factory_files.iter().all(|p| text(p) != "tampered"));
}

#[test]
fn test_a_checker_must_say_what_its_test_checks() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let dry = DryRunBackend::new(&env.settings.checker, &env.settings, Some(env.sim()));
    let blank = move |call: &AgentCall| -> Option<AgentResult> {
        let mut result = dry.run(call, None);
        if let Some(data) = result.data.as_mut() {
            data["open_description"] = json!(" ");
        }
        Some(result)
    };
    let agents = Arc::new(Scripted::new(&env).checker(blank));
    let tl = loop_with(&env, &agents, council("park the order"));
    let tid = claim_and_run(&env, &oid, &tl);
    let prompts = agents.role_calls("checker");
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].prompt.contains("Say in open_description and hidden_description what your test checks."));
    let stored = env.store().latest(&oid, "tests", &format!("{tid}/open")).unwrap();
    assert!(stored.is_none(), "a test that says nothing is not stored");
}

#[test]
fn test_an_open_file_that_holds_the_canary_or_a_sealed_item_is_refused_and_not_stored() {
    for leak in ["canary", "sealed"] {
        let env = testkit::env();
        let oid = new_order(&env);
        if leak == "sealed" {
            sealed_state(&env, &oid, SEALED_ITEM);
        }
        let dry = DryRunBackend::new(&env.settings.checker, &env.settings, Some(env.sim()));
        let calls = Mutex::new(0usize);
        let kind = leak.to_string();
        let leaky = move |call: &AgentCall| -> Option<AgentResult> {
            let leaked = call.workdir.join("tests/open/leak.py");
            let _ = std::fs::remove_file(&leaked);          // its next call starts with what this one left: it takes the leak out
            let result = dry.run(call, None);
            let mut count = calls.lock();
            if *count == 0 {                                // the first call leaks
                let text = if kind == "canary" { call.meta["canary"].as_str().unwrap_or_default().to_string() }
                           else { SEALED_ITEM.to_string() };
                std::fs::create_dir_all(leaked.parent().unwrap()).unwrap();
                std::fs::write(&leaked, format!("# {text}\n")).unwrap();
            }
            *count += 1;
            Some(result)
        };
        let agents = Arc::new(Scripted::new(&env).checker(leaky));
        let tl = loop_for(&env, &agents);
        let tid = claim_and_run(&env, &oid, &tl);
        let prompt = agents.role_calls("checker")[1].prompt.clone();
        assert!(prompt.contains("leak.py in the open part holds the canary or a sealed item."), "{leak}");
        assert!(prompt.contains("Makers read the open part, so only hidden files may."), "{leak}");
        let open = latest(&env, &oid, "tests", &format!("{tid}/open")).value["files"].clone();
        assert!(open.get("leak.py").is_none(), "{leak}");
        assert!(!journal_of(&env, &oid, &tid).iter().any(|v| v.to_string().contains(SEALED_ITEM)), "{leak}");
    }
}

#[test]
fn test_a_hidden_case_that_quotes_a_sealed_item_becomes_a_fixed_sentence() {
    let env = testkit::env();
    let oid = new_order(&env);
    sealed_state(&env, &oid, SEALED_ITEM);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "profile-ranges");
    let hidden = json!([{"name": "test_hidden.py", "part": "hidden", "passed": false, "exit": 1, "tail": "(hidden)"}]);
    let outcome = |case: String, details: &Value| TestOutcome {
        passed: false,
        case: Some(case),
        details: details.as_array().cloned().unwrap_or_default(),
        ..TestOutcome::default()
    };
    let quoted = outcome(format!("Hidden test: expected {SEALED_ITEM}"), &hidden);
    assert_eq!(ok(tl.case(&job, &quoted)), "Hidden test: test_hidden.py failed.");
    let plain = outcome("Hidden test: the gain was 3 dB.".into(), &hidden);
    assert_eq!(ok(tl.case(&job, &plain)), plain.case.clone().unwrap(), "a case with no sealed item is kept");
    let open_part = json!([{"name": "test_hidden.py", "part": "open", "passed": false, "exit": 1, "tail": "(hidden)"}]);
    let shown = outcome(format!("open: {SEALED_ITEM}"), &open_part);
    assert_eq!(ok(tl.case(&job, &shown)), shown.case.clone().unwrap(), "only a hidden case is withheld");
}

#[test]
fn test_the_hidden_folder_is_deleted_even_when_the_checker_raises() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let crash = |call: &AgentCall| -> Option<AgentResult> {
        let hidden = call.workdir.join("tests/hidden");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(hidden.join("test_hidden.py"), "print(1)\n").unwrap();
        std::fs::create_dir_all(call.workdir.join("sealed")).unwrap();
        panic!("the checker crashed");
    };
    let agents = Arc::new(Scripted::new(&env).checker(crash));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let folder = try_dir(&env, &oid, &tid, 1, "checker");
    assert!(!folder.join("tests/hidden").exists());
    assert!(!folder.join("sealed").exists());
}

#[test]
fn test_a_test_that_breaks_is_repaired_by_its_checker_and_the_maker_is_not_called_again() {
    let env = testkit::env();
    let oid = new_order(&env);
    let broke = Mutex::new(false);
    let breaking = tester(move |_, _| {
        let mut done = broke.lock();
        if *done {
            return None;
        }
        *done = true;
        Some(fault("test_open.py ended without its last line."))
    });
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents).with_tester(breaking);
    let tid = claim_and_run(&env, &oid, &tl);
    assert_eq!(agents.role_calls("maker").len(), 1);
    assert_eq!(agents.role_calls("checker").len(), 2);
    assert!(agents.role_calls("checker")[1].prompt.contains("test_open.py ended without its last line."));
    assert!(agents.role_calls("maker").iter().all(|c| !c.prompt.contains("ended without its last line")));
    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.result_version, 1, "the task posts");
    assert_eq!(st.tries, 1, "a repair is not a failed try");
    assert!(under(&env, &oid, "tests", &format!("{tid}/case/")).is_empty());
}

#[test]
fn test_a_test_that_breaks_every_time_fails_the_try_as_a_finding() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let count = Mutex::new(0usize);
    let always = tester(move |_, _| {
        let mut n = count.lock();
        *n += 1;
        if *n > 8 {                  // without the rule this would never end: the count below fails instead
            return Some(passing());
        }
        Some(fault("test_open.py ended without its last line."))
    });
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_with(&env, &agents, council("park the order")).with_tester(always);
    let tid = claim_and_run(&env, &oid, &tl);
    let finding: Vec<Value> = journal_of(&env, &oid, &tid).into_iter().filter(|v| v["text"] == CHECKER_CASE).collect();
    assert!(!finding.is_empty() && finding[0]["kind"] == "finding");
    assert!(under(&env, &oid, "tests", &format!("{tid}/case/")).is_empty());
    assert_eq!(agents.role_calls("checker").len(), 2, "one repair, then the finding");
}

// ───────────────────────── round 6: the red team's folder, stopped tries, what a checker may send ─────────────────────────

#[test]
fn test_a_red_team_that_opens_its_own_files_by_absolute_path_passes() {
    let (env, oid) = judged_env(3);
    let scripted = Arc::new(Scripted::new(&env));
    let hook: Hook = Box::new(|call: &AgentCall| {
        std::fs::create_dir_all(&call.workdir).unwrap();
        let read = format!("cat {}", call.workdir.join("result.json").display());
        std::fs::write(call.workdir.join("transcript.jsonl"), stream(&[tool_use(&read)])).unwrap();
        Some(verdict(true, ""))
    });
    let routed = Arc::new(Routed { inner: scripted.clone(), red: Mutex::default(), hook });
    run_task(&env, &oid, &red_loop(&env, &routed, council("more budget")), JUDGED);

    assert_eq!(status(&env, &oid, JUDGED), Status::Done);
    assert!(has_outcome(&env, &oid, JUDGED, "redteam", "pass"));
    assert!(env.runs.join(&oid).join("redteam").join(JUDGED).join("1-0").is_dir(),
            "the red team works in redteam/<task>/<try>-<approach>");
    assert!(!texts(&env, &oid, JUDGED).contains(&P8_RED_BREACH.to_string()));
    let red = routed.red.lock()[0].clone();
    let checker_dir = env.runs.join(&oid).join("checker").display().to_string();
    let red_dir = env.runs.join(&oid).join("redteam").display().to_string();
    assert!(red.deny_paths.contains(&checker_dir), "a red team is denied the whole checker folder");
    assert!(!red.deny_paths.contains(&red_dir), "a red team may use its own folder");
    assert!(scripted.role_calls("maker")[0].deny_paths.contains(&red_dir), "makers are denied redteam/");
}

#[test]
fn test_a_red_team_that_names_the_checker_folder_is_called_again_and_the_work_still_posts() {
    let (env, oid) = judged_env(3);
    let checker_root = env.runs.join(&oid).join("checker");
    std::fs::create_dir_all(&checker_root).unwrap();
    let checker_root = checker_root.canonicalize().unwrap().display().to_string();
    let scripted = Arc::new(Scripted::new(&env));
    let calls = Mutex::new(0usize);
    let hook: Hook = Box::new(move |call: &AgentCall| {
        std::fs::create_dir_all(&call.workdir).unwrap();
        let mut n = calls.lock();
        *n += 1;
        if *n == 1 {
            std::fs::write(call.workdir.join("transcript.jsonl"), stream(&[tool_use(&format!("ls {checker_root}"))])).unwrap();
        }
        Some(verdict(true, ""))
    });
    let routed = Arc::new(Routed { inner: scripted.clone(), red: Mutex::default(), hook });
    run_task(&env, &oid, &red_loop(&env, &routed, council("more budget")), JUDGED);

    assert_eq!(status(&env, &oid, JUDGED), Status::Done, "the maker's work still posts");
    assert_eq!(routed.red.lock().len(), 2);
    assert!(has_outcome(&env, &oid, JUDGED, "redteam", "void"));
    assert!(!has_outcome(&env, &oid, JUDGED, "maker", "void"), "a red team's breach is not the maker's");
    let found: Vec<Value> = journal_of(&env, &oid, JUDGED).into_iter().filter(|v| v["text"] == P8_RED_BREACH).collect();
    assert!(!found.is_empty() && found[0]["kind"] == "finding");
    assert!(!texts(&env, &oid, JUDGED).contains(&P8_BREACH.to_string()));
}

#[test]
fn test_a_red_team_without_a_verdict_is_called_once_more_and_then_the_approach_fails() {
    let (env, oid) = judged_env(3);
    let scripted = Arc::new(Scripted::new(&env));
    let hook: Hook = Box::new(|call: &AgentCall| {
        (call.meta["try"].as_i64() == Some(1)).then(|| AgentResult {
            ok: false,
            error: Some("it stopped".into()),
            ..AgentResult::default()
        })
    });
    let routed = Arc::new(Routed { inner: scripted, red: Mutex::default(), hook });
    run_task(&env, &oid, &red_loop(&env, &routed, council("more budget")), JUDGED);

    let reds: Vec<String> = env.store().attempts(&oid, Some(JUDGED)).unwrap().into_iter()
        .filter(|a: &Attempt| a.role == "redteam").map(|a| a.outcome).collect();
    assert_eq!(reds[..2].to_vec(), vec!["error", "error"]);
    assert!(has_outcome(&env, &oid, JUDGED, "maker", "error"));
    assert!(texts(&env, &oid, JUDGED).contains(&NO_VERDICT.to_string()));
    assert!(env.store().latest(&oid, "tests", &format!("{JUDGED}/case/1")).unwrap().is_none(), "no verdict is no test case");
    assert_eq!(status(&env, &oid, JUDGED), Status::Done, "the next try goes on");
}

#[test]
fn test_a_void_a_stopped_maker_and_an_invalid_answer_leave_no_case_and_the_next_maker_is_told() {
    let (env, oid) = judged_env(5);
    let store = env.eng.store.clone();
    let order = oid.clone();
    let maker = move |call: &AgentCall| -> Option<AgentResult> {
        match call.meta["try"].as_i64() {
            Some(1) => Some(AgentResult { ok: false, error: Some("the model ran out of time".into()), ..AgentResult::default() }),
            Some(2) => {                   // the hidden canary in its folder: a breach, a void
                std::fs::create_dir_all(&call.workdir).unwrap();
                let canary = store.canaries(&order).unwrap().into_iter().next().unwrap_or_default();
                std::fs::write(call.workdir.join("transcript.txt"), format!("ran: {canary}\n")).unwrap();
                Some(answered(answer(1)))
            }
            Some(3) => {
                let mut bad = answer(1);
                bad["numbers"] = json!("oops");
                Some(answered(bad))
            }
            _ => None,
        }
    };
    let scripted = Arc::new(Scripted::new(&env).maker(maker));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &scripted));
    assert_eq!(status(&env, &oid, &tid), Status::Done);

    assert!(under(&env, &oid, "tests", &format!("{tid}/case/")).is_empty(), "only a test's case becomes a test");
    let journal = texts(&env, &oid, &tid);
    assert!(journal.iter().any(|t| t.contains("ran out of time")));
    assert!(journal.contains(&BREACH.to_string()));
    assert!(journal.contains(&"The maker's answer is not valid: numbers must be a list.".to_string()));

    let makers = scripted.role_calls("maker");
    assert_eq!(makers.len(), 4);
    let told = &makers[3].prompt;
    assert!(told.contains("WHAT STOPPED EARLIER TRIES (no test comes from these):"));
    for line in ["- The maker stopped: the model ran out of time", &format!("- {BREACH}"),
                 "- The maker's answer is not valid: numbers must be a list."] {
        assert!(told.contains(line), "{line}");
    }
    for call in scripted.role_calls("checker") {
        assert!(!call.prompt.contains("ran out of time") && !call.prompt.contains(BREACH), "no checker hears of a stop");
    }
}

#[test]
fn test_the_next_maker_is_told_the_last_three_distinct_stops_oldest_first() {
    let cases: [(Vec<(i64, &str)>, Vec<&str>); 2] = [
        // newest first: three, one, one (a repeat, left out), two: so the last three are two, one, three, oldest first
        (vec![(1, "two"), (2, "one"), (3, "one"), (4, "three")], vec!["two", "one", "three"]),
        (vec![(1, "a"), (2, "b"), (3, "c"), (4, "d"), (5, "e")], vec!["c", "d", "e"]),
    ];
    for (stops, told) in cases {
        let (env, oid) = judged_env(9);
        let by_try: Vec<(i64, String)> = stops.iter().map(|(n, t)| (*n, t.to_string())).collect();
        let maker = move |call: &AgentCall| -> Option<AgentResult> {
            let n = call.meta["try"].as_i64()?;
            let (_, text) = by_try.iter().find(|(t, _)| *t == n)?;
            Some(AgentResult { ok: false, error: Some(text.clone()), ..AgentResult::default() })
        };
        let scripted = Arc::new(Scripted::new(&env).maker(maker));
        claim_and_run(&env, &oid, &loop_for(&env, &scripted));

        let prompt = scripted.role_calls("maker")[stops.len()].prompt.clone();
        let lines: Vec<String> = told.iter().map(|t| format!("- The maker stopped: {t}\n")).collect();
        let positions: Vec<usize> = lines.iter().map(|l| prompt.find(l.as_str()).expect("the line is in the prompt")).collect();
        assert!(positions.windows(2).all(|w| w[0] <= w[1]), "oldest first");
        assert!(lines.iter().all(|l| prompt.matches(l.as_str()).count() == 1), "each text once");
        let distinct: BTreeSet<&str> = stops.iter().map(|(_, t)| *t).collect();
        for text in distinct.iter().filter(|t| !told.contains(t)) {
            assert!(!prompt.contains(&format!("- The maker stopped: {text}\n")));
        }
    }
}

#[test]
fn test_a_checker_files_no_requests() {
    let (env, oid) = judged_env(3);
    let dry = DryRunBackend::new(&env.settings.checker, &env.settings, Some(env.sim()));
    let asking = move |call: &AgentCall| -> Option<AgentResult> {
        let mut result = dry.run(call, None);
        if let Some(data) = result.data.as_mut() {
            data["requests"] = json!([{"kind": "block", "title": "A block", "detail": "Needed."}]);
        }
        Some(result)
    };
    let agents = Arc::new(Scripted::new(&env).checker(asking));
    claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let filed = env.store().entries(&oid, "requests", Find::default()).unwrap().into_iter()
        .filter(|e| e.value.to_string().contains("A block")).count();
    assert_eq!(filed, 0, "a checker's requests are not filed (round 6)");
}

#[test]
fn test_a_checker_that_leaves_its_test_as_it_was_for_a_new_case_is_asked_again() {
    let (env, oid) = judged_env(3);
    let left = Mutex::new(false);
    let checker = move |call: &AgentCall| -> Option<AgentResult> {
        let mut done = left.lock();
        if call.meta["try"].as_i64() == Some(2) && !*done {
            *done = true;                  // the first checker call of try 2 leaves its test as it was
            return Some(answered(json!({"open_description": "a", "hidden_description": "b"})));
        }
        None
    };
    let maker = |call: &AgentCall| (call.meta["try"].as_i64() == Some(1)).then(wrong);
    let agents = Arc::new(Scripted::new(&env).maker(maker).checker(checker));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let second_try = agents.role_calls("checker").into_iter().filter(|c| c.meta["try"].as_i64() == Some(2)).count();
    assert_eq!(second_try, 2, "a checker that left its test as it was for a new case is asked again");
    assert_eq!(status(&env, &oid, &tid), Status::Done);
}

#[test]
fn test_a_rerun_copies_the_offered_library_files_too() {
    let env = testkit::env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let src = env.runs.join(&oid).join("pages/lib/block/model.bin");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, b"model").unwrap();
    // the block is offered by trace-ops (the blueprint has no "lib-task"): its files go to that task's runs
    let block = json!({"description": "a block", "task": "trace-ops", "rung": "lab",
                       "files": [{"name": "spice/model.bin", "path": "pages/lib/block/model.bin", "sha256": "x", "bytes": 5}]});
    env.store().put_entry(&oid, "library", "kv-block", &block, Put::by("trace-ops")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    std::fs::create_dir_all(folder.join("inputs")).unwrap();
    std::fs::create_dir_all(folder.join("tools")).unwrap();
    let rerun = json!({"moved": [], "previous": {"numbers": [], "summary": "", "artifacts": []}});
    let inp = inputs_at(&folder, Some(rerun));
    let ap = Approach::new(0, folder.join("approach-0"));
    let job = job_for(&tl, &oid, "trace-ops");
    ok(tl.prepare(&job, &ap, &inp, &Tests::default()));
    use std::os::unix::fs::PermissionsExt;
    let copied = ap.folder.join("previous/spice/model.bin");
    assert_eq!(std::fs::read(&copied).unwrap(), b"model");
    assert_eq!(std::fs::metadata(&copied).unwrap().permissions().mode() & 0o222, 0, "the copy is read-only");
}

#[test]
fn test_a_rerun_tests_the_earlier_answer_whole_and_posts_it_with_what_it_asked_left_out() {
    let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
    let spy = recording();
    let tl = tl.with_tester(spy.clone());
    run_task(&env, &oid, &tl, "fold-weights");
    let stored = env.eng.last_post(&oid, "fold-weights").unwrap().unwrap();
    let text = std::fs::read_to_string(PathBuf::from(&stored.workdir).join("answer.json")).unwrap();
    let earlier: Value = serde_json::from_str(&text).unwrap();
    let runs = spy.runs.lock();
    assert!(!runs.is_empty() && runs.last().unwrap().answer == earlier, "the test reads the earlier answer as it was");
}

#[test]
fn test_the_posted_earlier_answer_leaves_its_requests_library_tools_journal_and_decision_out() {
    // Python replaced Engine.post to see the answer it was given. Here the store is checked instead: a held post adds no
    // requests, library entries or journal entries, whatever the answer asked for.
    let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
    testkit::take(&env, &oid, "fold-weights");
    let mut ap = Approach::new(0, env.runs.join("held"));
    let mut full = answer(3);
    full["requests"] = json!([{"kind": "block", "title": "t", "detail": "d"}]);
    full["library"] = json!([{"name": "b"}]);
    full["tools"] = json!([{"name": "x"}]);
    full["journal"] = json!([{"finding": "f"}]);
    full["decision_needed"] = json!({"question": "q", "options": ["o"]});
    ap.answer = Some(full);
    ap.mark = Mark::Pass;
    let inp = inputs_at(&env.runs.join("held"), None);
    let job = job_for(&tl, &oid, "fold-weights");
    let before = env.store().entries(&oid, "requests", Find::default()).unwrap().len();
    ok(tl.post(&job, &inp, std::slice::from_mut(&mut ap), 0, true));
    assert_eq!(env.store().entries(&oid, "requests", Find::default()).unwrap().len(), before);
}

#[test]
fn test_whole_answers_take_every_missing_part_from_the_empty_answer() {
    let w = whole(&json!({"summary": "s", "numbers": null, "library": [{"name": "b"}]}), None, None);
    assert_eq!(w["summary"], "s");
    assert_eq!(w["numbers"], json!([]));
    assert_eq!(w["library"], json!([{"name": "b"}]));
    assert_eq!(w["requests"], json!([]));
    assert!(w["decision_needed"].is_null());
    assert_eq!(w["seal"], json!([]));
}

#[test]
fn test_the_empty_answer_is_the_one_in_assets_made_py() {
    let made = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/made.py")).unwrap();
    let start = made.find("EMPTY_ANSWER = {").expect("assets/made.py defines EMPTY_ANSWER");
    let body = &made[start + "EMPTY_ANSWER = ".len()..];
    let dict = &body[..body.find('}').unwrap() + 1];
    let python: Value = serde_json::from_str(&dict.replace("None", "null")).unwrap();
    assert_eq!(whole(&json!({}), None, None), python, "the empty answer is the one of assets/made.py");
}

/// A task loop on this machine, with agents that answer by the scripted hooks.
fn loop_on(env: &Env, machine: Arc<Machine>, agents: &Arc<Scripted>) -> TaskLoop {
    let agents: Arc<dyn AgentBackend> = agents.clone();
    TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), machine, Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council("more budget"))
}

/// A machine whose PATH holds a bubblewrap and a socat: the bubblewrap skips the options of its jail and runs the program
/// after them, so the sandbox is there and a test runs in it. The rest are the system's own programs.
fn sandboxed_machine(dir: &Path) -> Arc<Machine> {
    const BWRAP: &str = "#!/bin/sh
dir=
while true; do
  case \"$1\" in
    --ro-bind|--bind) shift 3 ;;
    --tmpfs|--dev|--proc) shift 2 ;;
    --chdir) dir=\"$2\"; shift 2 ;;
    --setenv) shift 3 ;;
    --unshare-*|--die-with-parent) shift ;;
    *) break ;;
  esac
done
[ -n \"$dir\" ] && cd \"$dir\"
exec \"$@\"
";
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("bwrap", BWRAP), ("socat", "#!/bin/sh\nexit 0\n")] {
        let program = bin.join(name);
        std::fs::write(&program, body).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = BTreeMap::from([("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display()))]);
    Arc::new(Machine::new(dir, dir, path))
}

#[test]
fn test_the_jail_gets_what_the_test_needs_worked_out_once_per_job() {
    // Python counted the calls of the monkeypatched machine. Here the machine is real, with fake programs: the needs are the
    // machine's own, the same for every jail the job makes.
    let dir = tempfile::tempdir().unwrap();
    let machine = sandboxed_machine(&dir.path().join("machine"));
    let env = env_with(|s| s.council.push(AgentConfig { kind: "command".into(), ..AgentConfig::default() }), |_| {});
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_on(&env, machine.clone(), &agents);
    let form = json!({"model": "tiny test model"});
    let needs = tl.needs(&env.settings, &form).expect("a live order in a sandbox has needs");
    assert_eq!(needs, machine.test_needs(Some(&form)));
    let jail = tl.jail(Some(&needs)).expect("a jail");
    let bwrap = machine.which("bwrap").unwrap();
    let (a, b) = (jail(&dir.path().join("a"), &IndexMap::new()), jail(&dir.path().join("b"), &IndexMap::new()));
    assert_eq!(a.first(), Some(&bwrap));
    assert_eq!(b.first(), Some(&bwrap));
}

#[test]
fn test_every_agent_call_names_what_its_shell_may_read() {
    let dir = tempfile::tempdir().unwrap();
    let machine = sandboxed_machine(&dir.path().join("machine"));
    let env = env_with(|s| s.council.push(AgentConfig { kind: "command".into(), ..AgentConfig::default() }), |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_on(&env, machine, &agents);
    let settings = tl.engine.order_settings(&oid).unwrap();
    let form = env.store().get_order(&oid).unwrap().unwrap().form;
    let expected = tl.needs(&settings, &form).expect("a live order in a sandbox has needs");
    claim_and_run(&env, &oid, &tl);
    let calls = agents.calls.lock().clone();
    assert!(calls.iter().any(|c| c.role == "maker") && calls.iter().any(|c| c.role == "checker"));
    assert!(calls.iter().all(|c| c.read_paths == expected), "every call reads what its shell may read");
}

#[test]
fn test_a_checker_that_leaves_its_test_as_it_was_for_a_new_decision_is_asked_again() {
    let env = testkit::env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let files_of = |key: &str, hidden: bool| -> Files {
        let entry = if hidden { env.store().latest_with_hidden(&oid, "tests", key) }
                    else { env.store().latest(&oid, "tests", key) };
        let value = entry.unwrap().unwrap().value;
        value["files"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
            .collect()
    };
    let open_files = files_of(&format!("{tid}/open"), false);
    let hidden_files = files_of(&format!("{tid}/hidden"), true);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, &tid);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try");
    std::fs::create_dir_all(&folder).unwrap();
    let data = json!({"open_description": "a", "hidden_description": "b"});
    let check = |decisions: Vec<Value>, rerun: Option<Value>, answer: &Value, open: &Files, cases: Vec<String>| -> Vec<String> {
        let mut inp = inputs_at(&folder, rerun);
        inp.n = 2;
        inp.decisions = decisions;
        inp.cases = cases;
        ok(tl.test_problems(&job, &inp, answer, open, &hidden_files))
    };
    let new = vec![json!({"choice": "a new choice"})];
    let unchanged = json!({"open_description": "a", "hidden_description": "b",
                           "unchanged_because": "The decision leaves the check as it was."});
    let mut extra = open_files.clone();
    extra.insert("extra.py".into(), "print('{}')".into());
    assert_eq!(check(new.clone(), None, &data, &open_files, vec![]), vec![LEFT.to_string()]);
    assert!(check(new.clone(), None, &unchanged, &open_files, vec![]).is_empty());
    assert!(check(new.clone(), None, &data, &extra, vec![]).is_empty(), "a changed test is not left as it was");
    assert!(check(vec![], None, &data, &open_files, vec![]).is_empty(), "a moved input alone does not ask for a change");
    assert_eq!(check(vec![], None, &data, &open_files, vec!["a broken case".into()]), vec![LEFT.to_string()],
               "a new journal case asks for a change too (§5.5 W, round 6)");
    let covered = json!({"open_description": "a", "hidden_description": "b",
                         "unchanged_because": "The case is covered already."});
    assert!(check(vec![], None, &covered, &open_files, vec!["a broken case".into()]).is_empty());
    let floorplan = json!({"reopened": [{"by": "floorplan"}]});
    assert_eq!(check(vec![], Some(floorplan), &data, &open_files, vec![]), vec![LEFT.to_string()]);
    assert!(check(vec![], Some(json!({"reopened": [{"by": "x", "ruler": "check-drc"}]})), &data, &open_files, vec![]).is_empty(),
            "a changed ruler changes no test");
}

#[test]
fn test_a_rejected_maker_file_is_refused_before_any_test() {
    let env = testkit::env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    std::fs::create_dir_all(folder.join("approach-0/outputs")).unwrap();
    std::fs::write(folder.join("approach-0/outputs/chip.gds"), b"same").unwrap();
    std::fs::create_dir_all(folder.join("inputs")).unwrap();
    let rerun = json!({"moved": [], "reopened": [{"by": "foundry-accept", "argument": "The seal ring is open."}],
                       "previous": {"numbers": [], "summary": "", "artifacts": [
                           {"name": "chip.gds", "path": "pages/x/chip.gds", "sha256": sha256_hex(b"same")}]}});
    let inp = inputs_at(&folder, Some(rerun));
    let mut ap = Approach::new(0, folder.join("approach-0"));
    let mut given = answer(1);
    given["artifacts"] = json!(["chip.gds"]);
    ap.answer = Some(given);
    let job = job_for(&tl, &oid, "finish-gdsii");
    assert_eq!(ok(tl.rejected_again(&job, &inp, &ap)), Some("The seal ring is open.".to_string()));
    std::fs::write(folder.join("approach-0/outputs/chip.gds"), b"changed").unwrap();
    assert_eq!(ok(tl.rejected_again(&job, &inp, &ap)), None);
}

// ───────────────────────── approaches made one after another (settings approaches_in_turn) ─────────────────────────

fn turn_env(max_tries: i64) -> (Env, String) {
    let env = env_with(|s| {
        s.approaches = 3;
        s.approaches_in_turn = true;
        s.max_tries = max_tries;
    }, |_| {});
    let oid = new_order(&env);
    (env, oid)
}

#[test]
fn test_one_after_another_the_first_passes_and_nobody_else_is_called() {
    let (env, oid) = turn_env(3);
    let scripted = Arc::new(Scripted::new(&env));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &scripted));
    assert_eq!(status(&env, &oid, &tid), Status::Done);
    assert_eq!(scripted.role_calls("maker").len(), 1, "the first approach passed: no other is made");
}

#[test]
fn test_one_after_another_the_first_fails_the_second_passes_and_the_third_is_never_made() {
    let (env, oid) = turn_env(3);
    let scripted = Arc::new(Scripted::new(&env).maker(|call| (call.meta["approach"].as_i64() == Some(0)).then(wrong)));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &scripted));
    assert_eq!(status(&env, &oid, &tid), Status::Done);
    assert_eq!(env.eng.state(&oid, &tid).unwrap().result_version, 1, "the second approach is posted");
    let made: Vec<i64> = scripted.role_calls("maker").iter().filter_map(|c| c.meta["approach"].as_i64()).collect();
    assert_eq!(made, vec![0, 1], "the third is never made");
}

#[test]
fn test_one_after_another_all_three_fail_and_the_try_fails_with_the_first_case() {
    let (env, oid) = turn_env(1);
    let scripted = Arc::new(Scripted::new(&env).maker(|_| Some(wrong())));
    let tl = loop_with(&env, &scripted, council("park the order"));
    let tid = claim_and_run(&env, &oid, &tl);
    let made = scripted.role_calls("maker");
    assert_eq!(made.len(), 3, "every approach is made, one after another");
    let first = env.store().attempts(&oid, Some(&tid)).unwrap().into_iter()
        .find(|a| a.role == "maker" && a.approach == 0).expect("the first approach has an attempt");
    assert!(!first.summary.is_empty(), "the first approach says why it failed");
    assert_eq!(under(&env, &oid, "tests", &format!("{tid}/case/")).len(), 1, "one case: the first approach's");
}

#[test]
fn test_one_after_another_the_money_runs_out_after_the_first() {
    let env = env_with(|s| {
        s.approaches = 3;
        s.approaches_in_turn = true;
        s.cap_usd = 0.5;
    }, |_| {});
    let oid = new_order(&env);
    let spend = |_: &AgentCall| {
        let mut result = wrong();
        result.cost_usd = 0.5;
        Some(result)
    };
    let scripted = Arc::new(Scripted::new(&env).maker(spend));
    claim_and_run(&env, &oid, &loop_with(&env, &scripted, council("park the order")));
    assert_eq!(scripted.role_calls("maker").len(), 1, "no money for the second: it is not made");
}

#[test]
fn test_one_after_another_the_inputs_move_while_the_second_is_made_and_the_same_try_starts_again() {
    let (env, oid) = turn_env(3);
    let eng = env.eng.clone();
    let oid_moved = oid.clone();
    let moved = Mutex::new(false);
    let maker = move |call: &AgentCall| -> Option<AgentResult> {
        if call.task_id != "fold-weights" {
            return None;
        }
        if call.meta["approach"].as_i64() == Some(0) {
            return Some(wrong());
        }
        let mut done = moved.lock();
        if !*done {
            *done = true;
            move_number_with(&eng, &oid_moved, "trace-ops", 9);
        }
        None
    };
    let scripted = Arc::new(Scripted::new(&env).maker(maker));
    let tl = loop_for(&env, &scripted);
    run_task(&env, &oid, &tl, "trace-ops");
    run_task(&env, &oid, &tl, "fold-weights");
    let approach0 = scripted.role_calls("maker").iter()
        .filter(|c| c.task_id == "fold-weights" && c.meta["approach"].as_i64() == Some(0)).count();
    assert!(approach0 >= 2, "the approaches are made again on the moved inputs");
}

/// move_number with an engine instead of an env (a maker's hook has no env).
fn move_number_with(eng: &factory_engine::Engine, oid: &str, tid: &str, value: i64) {
    let mut st = eng.store.get_state(oid, tid).unwrap();
    st.status = Status::Active;
    st.lease = Some(LOOP.into());
    st.lease_expires = Some(factory_core::util::now() + 60.0);
    eng.store.save_state(&st).unwrap();
    let mut ans = answer(1);
    ans["numbers"] = json!([{"name": "moved", "value": value, "page": "orders"}]);
    eng.post(oid, tid, LOOP, None, &ans, &st.inputs, None, false).unwrap();
}

#[test]
fn test_a_restart_asked_during_the_recheck_starts_the_rerun_over() {
    let (env, oid, _agents, tl) = rerun_env(1.0, |s| s);
    let store = env.eng.store.clone();
    let asked = oid.clone();
    // the flag is raised while the earlier test runs: a claim clears it, so it cannot be set before the try
    let raised = Mutex::new(false);
    let raise = tester(move |_, _| {
        let mut done = raised.lock();
        if !*done {
            *done = true;
            let mut st = store.get_state(&asked, "fold-weights").unwrap();
            st.restart = true;
            store.save_state(&st).unwrap();
        }
        None
    });
    let tl = tl.with_tester(raise);
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(outcomes(&env, &oid, "fold-weights"),
               seq(&[("checker", "pass"), ("maker", "pass"), ("checker", "pass"), ("recheck", "expired"), ("recheck", "pass")]),
               "the recheck stops at the flag, and the rerun starts over and posts");
    assert!(!env.eng.state(&oid, "fold-weights").unwrap().restart, "the rerun clears the flag");
}

#[test]
fn test_a_recommendation_that_still_holds_is_not_asked_again_by_the_recheck() {
    let env = testkit::env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "predict-lock");
    let mut sim = env.sim();
    sim["staleKeep"] = json!(1.0);
    sim["fail"] = json!({});
    let first = council("recommend tapeout");
    let tl = loop_with(&env, &Arc::new(Scripted::with_sim(&env, sim.clone())), first.clone());
    assert!(drive(&env, &oid, &tl, || status(&env, &oid, "predict-lock") == Status::Done, 100));
    assert_eq!(first.asked.lock().len(), 1, "the closing council sits once");

    move_number(&env, &oid, "fault-sim", 6);
    let again = council("change something first");
    let tl = loop_with(&env, &Arc::new(Scripted::with_sim(&env, sim)), again.clone());
    run_task(&env, &oid, &tl, "predict-lock");
    assert!(has_outcome(&env, &oid, "predict-lock", "recheck", "pass"), "{:?}", outcomes(&env, &oid, "predict-lock"));
    assert!(again.asked.lock().is_empty(), "a recommendation that still holds is not sat on again");
}

#[test]
fn test_a_recheck_whose_agent_is_unavailable_closes_its_attempt_as_expired() {
    let (env, oid, _agents, _tl) = rerun_env(1.0, |s| {
        s.checker(|call| {
            if call.task_id == "fold-weights" && call.prompt.contains("ended without its last line.") {
                return Some(AgentResult { ok: false, error: Some("not logged in".into()), unavailable: true,
                                          ..AgentResult::default() });
            }
            None
        })
    });
    let broke = Mutex::new(false);
    let breaking = tester(move |_, _| {
        let mut done = broke.lock();
        if *done {
            return None;
        }
        *done = true;
        Some(fault("test_open.py ended without its last line."))
    });
    let tl = _tl.with_tester(breaking);
    run_task(&env, &oid, &tl, "fold-weights");
    let rechecks: Vec<_> = env.store().attempts(&oid, Some("fold-weights")).unwrap().into_iter()
        .filter(|a| a.role == "recheck").collect();
    assert_eq!(rechecks.len(), 1);
    assert_eq!(rechecks[0].outcome, "expired", "as Python does: an agent that is not there closes the recheck as expired");
    assert!(rechecks[0].ended_at.is_some());
    assert!(!has_outcome(&env, &oid, "fold-weights", "recheck", "pass"));
}
