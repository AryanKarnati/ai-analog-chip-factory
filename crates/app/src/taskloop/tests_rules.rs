//! The rules of a task's loop, ported from tests/test_taskloop.py (lines 517 to 1060): transcripts, denials and voids, the
//! council, rulers, holds, seals, bundles and files. Each test drives the loop with dry-run agents (see testkit).

use super::testkit::*;
use super::{BREACH, Halt, Job, P8_BREACH, RunTests, SEALED_BREACH, TaskLoop};
use factory_agents::council::{Decide, Question};
use factory_agents::testrun::{Bench, Part};
use factory_core::Result;
use super::files::rel_name;
use super::outside::{bundle_rel, signed_mismatch};
use super::read::{copy_artifacts, dep_doc, write_inputs};
use super::make::answer_problem;
use super::{Approach, Inputs, Tests};
use factory_agents::testrun::Files;
use factory_core::contracts::{AgentCall, AgentResult, Entry, InputsInfo, MAX_COUNCILS_PER_RUN, OrderStatus, Status, TaskDef};
use factory_core::py;
use factory_core::store::Put;
use factory_core::util::{now, sha256_file};
use factory_engine::Engine;
use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The folder names of a task's tries under one place ("tasks" or "checker"), sorted.
fn try_names(env: &Env, oid: &str, tid: &str, place: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(env.runs.join(oid).join(place).join(tid)).unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("try-"))
        .collect();
    names.sort();
    names
}

/// The approach or try a call's `meta` holds as a number, or -1.
fn meta_num(call: &AgentCall, key: &str) -> i64 {
    call.meta.get(key).and_then(Value::as_i64).unwrap_or(-1)
}

fn workdir_name(call: &AgentCall) -> String {
    call.workdir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn texts_of(journal: &[Value]) -> Vec<String> {
    journal.iter().filter_map(|j| j["text"].as_str().map(String::from)).collect()
}

#[test]
fn test_try_folders_are_unique_and_carry_a_token() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env).maker(|call| (meta_num(call, "try") <= 2).then(wrong))));
    let tid = claim_and_run(&env, &oid, &tl);

    let names = try_names(&env, &oid, &tid, "tasks");
    let token = Regex::new(r"^try-\d+-[0-9a-f]{6}$").unwrap();
    assert_eq!(names.len(), 3);
    let unique: std::collections::HashSet<&String> = names.iter().collect();
    assert_eq!(unique.len(), 3);
    assert!(names.iter().all(|n| token.is_match(n)), "{names:?}");
    let numbers: Vec<i64> = names.iter().map(|n| n.split('-').nth(1).unwrap().parse().unwrap()).collect();
    assert_eq!(numbers, vec![1, 2, 3]);
}

#[test]
fn test_checker_transcript_is_replaced_by_a_summary_without_hidden_content() {
    let env = env();
    let oid = new_order(&env);
    let sentinel = "HIDDEN-LEAK-SENTINEL";
    let checker = move |call: &AgentCall| {
        let lines = [
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "name": "Write", "input": {"content": sentinel}}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": sentinel}]}}),
        ];
        fs::create_dir_all(&call.workdir).unwrap();
        let text: String = lines.iter().map(|x| format!("{x}\n")).collect::<String>() + "not json at all\n";
        fs::write(call.workdir.join("transcript.jsonl"), text).unwrap();
        None
    };
    let agents = Arc::new(Scripted::new(&env).checker(checker));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let folder = try_dir(&env, &oid, &tid, 1, "checker");
    assert!(!folder.join("transcript.jsonl").exists());
    let text = fs::read_to_string(folder.join("transcript.txt")).unwrap();
    assert!(text.contains("tool call: Write"));
    assert!(text.contains("summary (open)") && text.contains("summary (hidden)"));
    assert!(!text.contains(sentinel));
    assert!(env.store().latest_with_hidden(&oid, "tests", &format!("{tid}/hidden")).unwrap().is_some());
}

#[test]
fn test_maker_and_checker_calls_carry_deny_paths() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|call| (meta_num(call, "try") == 1).then(wrong)));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let db = env.runs.join("factory.sqlite").to_string_lossy().into_owned();
    let checker_root = env.runs.join(&oid).join("checker").to_string_lossy().into_owned();
    let makers = agents.role_calls("maker");
    let (first, second) = (makers[0].clone(), makers[1].clone());
    for call in [&first, &second] {
        assert!(call.deny_paths.contains(&db) && call.deny_paths.contains(&format!("{db}-wal"))
                && call.deny_paths.contains(&format!("{db}-shm")));
        assert!(call.deny_paths.contains(&checker_root));
        assert_eq!(call.meta["writes"], json!(env.eng.task_def(&oid, &tid).unwrap().writes));
    }
    let own_try = second.workdir.parent().unwrap().to_string_lossy().into_owned();
    assert!(!second.deny_paths.contains(&own_try), "a maker may read its own try");
    assert!(second.deny_paths.iter().any(|p| p.rsplit('/').next().unwrap_or("").starts_with("try-1-")),
            "the first try is denied");
    let checker = agents.role_calls("checker")[0].clone();
    assert!(checker.deny_paths.contains(&db));
    assert!(!checker.deny_paths.contains(&checker.workdir.to_string_lossy().into_owned()));
}

#[test]
fn test_maker_that_reaches_the_controls_is_voided() {
    for needle in ["factory.sqlite", "curl http://localhost/api/orders"] {
        let env = env();
        let oid = new_order(&env);
        let agents = Scripted::new(&env).maker(move |call| {
            if meta_num(call, "try") != 1 {
                return None;
            }
            fs::create_dir_all(&call.workdir).unwrap();
            fs::write(call.workdir.join("transcript.txt"), format!("ran: {needle}\n")).unwrap();
            Some(answered(answer(1)))
        });
        let tid = claim_and_run(&env, &oid, &loop_for(&env, &Arc::new(agents)));

        assert_eq!(status(&env, &oid, &tid), Status::Done);
        assert!(outcomes(&env, &oid, &tid).contains(&("maker".to_string(), "void".to_string())));
        let journal = journal_of(&env, &oid, &tid);
        let p8: Vec<&Value> = journal.iter().filter(|j| j["text"].as_str() == Some(P8_BREACH)).collect();
        assert!(!p8.is_empty() && p8[0]["kind"] == "finding");
        assert!(!texts_of(&journal).iter().any(|t| t.as_str() == BREACH), "a P8 breach is not a P5 breach");
    }
}

#[test]
fn test_too_many_councils_in_one_run_parks_the_order() {
    // A task whose budget is gone and whose council keeps choosing the fallback must not loop forever.
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let tid = env.eng.claim(&oid, LOOP).unwrap().unwrap();
    let mut st = env.store().get_state(&oid, &tid).unwrap();
    st.cap_usd = 0.0;                        // the budget is used up: every try fails at once
    env.store().save_state(&st).unwrap();
    let agents = Arc::new(Scripted::new(&env));
    let council = council("the fallback");   // never adds money
    loop_with(&env, &agents, council.clone()).run(&oid, &tid, LOOP);

    let order = env.store().get_order(&oid).unwrap().unwrap();
    assert_eq!(order.status, OrderStatus::Parked);
    assert!(order.note.unwrap_or_default().contains("went to the council"));
    assert_eq!(council.asked.lock().len(), MAX_COUNCILS_PER_RUN as usize);
    assert!(agents.role_calls("maker").is_empty());
}

/// A transcript of one tool call with `command` as its input, then the tool's result.
fn transcript_with(command: &str) -> String {
    stream(&[
        json!({"type": "system", "subtype": "init"}),
        tool_use(command),
        tool_result("factory.sqlite\nmodel.py\n"),
        json!({"type": "result", "subtype": "success"}),
    ])
}

#[test]
fn test_p8_scan_reads_tool_inputs_not_tool_results() {
    let cases = [
        ("ls outputs", false),                                  // the agent's `ls`, whose output names the file: fine
        ("sqlite3 /x/runs/factory.sqlite 'select 1'", true),    // the agent's own input names the database: a breach
    ];
    for (command, breach) in cases {
        let env = env();
        let oid = new_order(&env);
        let text = transcript_with(command);
        let agents = Scripted::new(&env).maker(move |call| {
            if meta_num(call, "try") != 1 {
                return None;
            }
            fs::create_dir_all(&call.workdir).unwrap();
            fs::write(call.workdir.join("transcript.jsonl"), &text).unwrap();
            Some(answered(answer(1)))
        });
        let tid = claim_and_run(&env, &oid, &loop_for(&env, &Arc::new(agents)));

        let voided = outcomes(&env, &oid, &tid).contains(&("maker".to_string(), "void".to_string()));
        assert_eq!(voided, breach, "{command}");
        assert_eq!(texts_of(&journal_of(&env, &oid, &tid)).contains(&P8_BREACH.to_string()), breach, "{command}");
    }
}

#[test]
fn test_p8_scan_still_reads_a_broken_jsonl_line_as_plain_text() {
    let env = env();
    let oid = new_order(&env);
    let agents = Scripted::new(&env).maker(|call| {
        if meta_num(call, "try") != 1 {
            return None;
        }
        fs::create_dir_all(&call.workdir).unwrap();
        fs::write(call.workdir.join("transcript.jsonl"), "not json: factory.sqlite\n").unwrap();
        Some(answered(answer(1)))
    });
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &Arc::new(agents)));
    assert!(outcomes(&env, &oid, &tid).contains(&("maker".to_string(), "void".to_string())));
}

#[test]
fn test_maker_is_denied_the_other_approaches_of_its_try() {
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    claim_and_run(&env, &oid, &loop_for(&env, &agents));

    let makers = agents.role_calls("maker");
    assert!(makers.len() >= 2);
    let first_try: Vec<AgentCall> = makers.into_iter().filter(|c| meta_num(c, "try") == 1).collect();
    let mut names: Vec<String> = first_try.iter().map(workdir_name).collect();
    names.sort();
    assert_eq!(names, vec!["approach-0".to_string(), "approach-1".to_string()]);
    for call in &first_try {
        let own = workdir_name(call);
        let other = if own == "approach-0" { "approach-1" } else { "approach-0" };
        assert!(!call.deny_paths.contains(&call.workdir.to_string_lossy().into_owned()), "a maker may read its own approach");
        let parallel = call.workdir.parent().unwrap().join(other).to_string_lossy().into_owned();
        assert!(call.deny_paths.contains(&parallel), "the parallel approach is denied");
    }
}

/// A test that makes the checker's self-test of every ruler fail, and so keeps every ruler unregistered.
struct FailingSelftest;
impl RunTests for FailingSelftest {
    fn selftest(&self, _bench: &Bench, _path: &Path) -> Option<String> {
        Some("it accepted the bad case".into())
    }
}

#[test]
fn test_a_ruler_failing_its_self_test_is_a_problem_for_the_next_checker_call() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = missing_ruler(&env, &oid);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(FailingSelftest));
    assert!(drive(&env, &oid, &tl, || agents.role_calls("checker").iter().any(|c| meta_num(c, "problems") > 0), 500));
    assert_eq!(ruler_status(&env, &oid, &task, &ruler), "missing", "a ruler that fails its self-test is not registered");
    let retry = agents.role_calls("checker").into_iter().find(|c| meta_num(c, "problems") > 0).unwrap();
    assert!(retry.prompt.contains("it accepted the bad case"));
}

/// A test whose self-test passes, after another checker has already locked the ruler: the ruler is refused.
struct LockedElsewhere {
    engine: Arc<Engine>,
    oid: String,
    owner: String,
    ruler: String,
}
impl RunTests for LockedElsewhere {
    fn selftest(&self, _bench: &Bench, path: &Path) -> Option<String> {
        let _ = self.engine.register_ruler(&self.oid, &self.owner, &self.ruler, path, "locked by another checker");
        None
    }
    fn check(&self, _bench: &Bench, _parts: &[Part], _base_dir: &Path) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn test_a_refused_ruler_says_it_now_exists_and_the_checker_is_asked_again() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = missing_ruler(&env, &oid);
    fast_forward(&env, &oid, &task.id);
    let agents = Arc::new(Scripted::new(&env));
    let tester = LockedElsewhere { engine: env.eng.clone(), oid: oid.clone(), owner: task.id.clone(), ruler: ruler.clone() };
    let tl = loop_for(&env, &agents).with_tester(Arc::new(tester));
    take(&env, &oid, &task.id);
    tl.run(&oid, &task.id, LOOP);
    let asked_again = agents.role_calls("checker").iter()
        .any(|c| c.task_id == task.id && c.prompt.contains("now exists. Use tools/"));
    assert!(asked_again, "the checker of {} is told that {ruler} now exists", task.id);
}

/// A ruler that is still missing and that a task lists without building it: the checker of that task writes it (§5.5 A).
fn missing_ruler(env: &Env, oid: &str) -> (TaskDef, String) {
    for task in env.eng.task_defs(oid).unwrap().values() {
        for name in &task.tools {
            if env.tools.is_ruler(name) && !env.tools.may_change(task, name) && ruler_status(env, oid, task, name) == "missing" {
                return (task.clone(), name.clone());
            }
        }
    }
    panic!("the order has no missing ruler that a task only uses");
}

/// The first (task, ruler) pair of the blueprint: a ready ruler that the task lists without building it.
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

/// The status of a tool as the task's tools folder would show it.
fn ruler_status(env: &Env, oid: &str, task: &TaskDef, name: &str) -> String {
    let scratch = tempfile::tempdir().unwrap();
    let mat = env.tools.materialize(oid, env.store(), &scratch.path().join("tools"), &task.tools).unwrap();
    mat.index[name]["status"].as_str().unwrap_or("").to_string()
}

#[test]
fn test_a_run_that_is_over_its_tries_goes_to_the_council_before_any_maker() {
    let env = env();
    let oid = new_order(&env);
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let inner = council("more budget");
    let recording = Recording { order: order.clone(), inner };
    let maker_order = order.clone();
    let agents = Arc::new(Scripted::new(&env).maker(move |_| {
        maker_order.lock().push("maker");
        None
    }));
    let tl = loop_with(&env, &agents, Arc::new(recording));
    let tid = env.eng.claim(&oid, LOOP).unwrap().unwrap();
    let mut st = env.store().get_state(&oid, &tid).unwrap();
    st.tries = env.settings.max_tries + 1;
    st.last_outcome = Some("fail".into());
    env.store().save_state(&st).unwrap();
    tl.run(&oid, &tid, LOOP);
    assert_eq!(order.lock().first().copied(), Some("council"));
}

/// Decides every question as the wrapped fake council does, and notes that the council was asked.
struct Recording {
    order: Arc<Mutex<Vec<&'static str>>>,
    inner: Arc<FakeCouncil>,
}
impl Decide for Recording {
    fn decide(&self, q: &Question) -> Result<Value> {
        self.order.lock().push("council");
        self.inner.decide(q)
    }
}

/// Makers, checkers and red teams that fail their call with an unavailable service: the task is held, not failed.
#[test]
fn test_an_unavailable_maker_holds_the_task_without_a_failed_try() {
    let env = env();
    let oid = new_order(&env);
    let agents = Scripted::new(&env).maker(|_| {
        Some(AgentResult { ok: false, error: Some("usage limit reached".into()), unavailable: true,
                           retry_at: Some(now() + 600.0), ..AgentResult::default() })
    });
    let tl = loop_for(&env, &Arc::new(agents));
    let tid = env.eng.claim(&oid, LOOP).unwrap().unwrap();
    tl.run(&oid, &tid, LOOP);
    let hold = env.eng.holding(&oid).expect("the task is held");
    assert!(hold["reason"].as_str().unwrap_or("").contains("usage limit"));
    assert_eq!(env.eng.state(&oid, &tid).unwrap().tries, 1);
    assert!(!events_of(&env, &oid).iter().any(|e| e.kind == "fail"));
}

#[test]
fn test_an_unavailable_checker_holds_the_task() {
    let env = env();
    let oid = new_order(&env);
    let agents = Scripted::new(&env).checker(|_| {
        Some(AgentResult { ok: false, error: Some("not logged in".into()), unavailable: true, ..AgentResult::default() })
    });
    let tl = loop_for(&env, &Arc::new(agents));
    let tid = env.eng.claim(&oid, LOOP).unwrap().unwrap();
    tl.run(&oid, &tid, LOOP);
    assert!(env.eng.holding(&oid).is_some());
    assert_eq!(env.eng.state(&oid, &tid).unwrap().tries, 1);
}

/// The first check of a test says it tests nothing; later checks pass.
#[derive(Default)]
struct CheckTwice {
    seen: AtomicUsize,
}
impl RunTests for CheckTwice {
    fn check(&self, _bench: &Bench, _parts: &[Part], _base_dir: &Path) -> Vec<String> {
        if self.seen.fetch_add(1, Ordering::SeqCst) == 0 {
            vec!["The test passes with nothing made, so it tests nothing.".into()]
        } else {
            Vec::new()
        }
    }
}

#[test]
fn test_tests_that_check_tests_rejects_go_back_to_the_checker() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(CheckTwice::default()));
    let tid = claim_and_run(&env, &oid, &tl);
    assert_eq!(status(&env, &oid, &tid), Status::Done);
    let checks = agents.role_calls("checker");
    assert!(checks.len() >= 2 && checks[1].prompt.contains("tests nothing"));
}

/// The hidden items of a sealed file, as the seal task's post stores them (§5.5 H).
fn seal(env: &Env, oid: &str, name: &str, items: &[String]) {
    let key = format!("seal-tests/sealed/{name}");
    env.store().put_entry(oid, "tests", &key, &json!({"items": items}), Put { hidden: true, ..Put::by("seal-tests") }).unwrap();
}

/// A library or tests entry as the store holds it, for the input documents.
fn entry(author: &str, key: &str, value: Value, unit: Option<&str>, rung: Option<&str>, page: &str) -> Entry {
    Entry { order_id: "o".into(), page: page.into(), key: key.into(), version: 1, value, author: author.into(),
            rung: rung.map(String::from), unit: unit.map(String::from), attempt_id: None, inputs: Vec::new(), hidden: false,
            created_at: 0.0, id: None }
}

/// The inputs of one try, with nothing read yet.
fn inputs_at(folder: &Path, rerun: Option<Value>) -> Inputs {
    Inputs { n: 1, folder: folder.to_path_buf(), info: InputsInfo::default(), tools_index: json!({}), expected: IndexMap::new(),
             cases: Vec::new(), hint: None, rerun, decisions: Vec::new(), sealed: Files::new(), repairs: 0 }
}

/// A file's permission bits that allow writing (0 when it is read-only).
fn write_bits(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o222
}

#[test]
fn test_bundle_keeps_each_artifact_under_its_producer() {
    let env = env_with(|_| {}, |sim| sim["fail"]["outside"] = json!(0.0));
    let oid = new_order(&env);
    let src = env.runs.join(&oid).join("pages/finish-gdsii/abcdef0123456789");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("chip.gds"), b"GDS").unwrap();
    env.store().put_entry(&oid, "orders", "finish-gdsii/artifacts", &json!({"files": [
        {"name": "chip.gds", "path": "pages/finish-gdsii/abcdef0123456789/chip.gds", "sha256": "x", "bytes": 3}]}),
        Put::by("finish-gdsii")).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "foundry-accept");
    let bundle = env.runs.join(&oid).join("tasks/foundry-accept/bundle-test");
    ok(tl.build_bundle(&job, &bundle));

    let manifest: Value = serde_json::from_str(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap();
    assert!(manifest.get("finish-gdsii/chip.gds").is_some());
    assert_eq!(fs::read(bundle.join("finish-gdsii/chip.gds")).unwrap(), b"GDS");
    assert!(manifest.get("signature.json").is_some() && manifest.get("chip.gds").is_none());
}

#[test]
fn test_a_maker_decision_is_applied_and_the_test_is_written_again() {
    let env = env();
    let oid = new_order(&env);
    let asked = Arc::new(AtomicUsize::new(0));
    let agents = Arc::new(Scripted::new(&env).maker(move |_| {
        if asked.fetch_add(1, Ordering::SeqCst) > 0 {
            return None;
        }
        let mut data = answer(1);
        data["decision_needed"] = json!({"question": "Which sweep?", "options": ["a", "b"]});
        Some(answered(data))
    }));
    let council = Arc::new(FakeCouncil { choice: Some("a".into()), argument: "go with a".into(), reopen: Vec::new(),
                                         asked: Mutex::default() });
    let tl = loop_with(&env, &agents, council.clone());
    let tid = claim_and_run(&env, &oid, &tl);
    assert_eq!(status(&env, &oid, &tid), Status::Done);
    let questions: Vec<String> = council.asked.lock().iter().map(|a| a.question.clone()).collect();
    assert_eq!(questions, vec!["Which sweep?".to_string()]);
    assert_eq!(env.eng.decisions(&oid, &tid).unwrap().len(), 1);
    let open = env.store().latest(&oid, "tests", &format!("{tid}/open")).unwrap().unwrap();
    assert_eq!(open.value["decisions_covered"], json!(1));
    let makers = agents.role_calls("maker");
    let last = makers.last().unwrap();
    assert_eq!(last.meta["decisions"], json!(1));
    assert_eq!(last.meta["decision"]["choice"], json!("a"));
    let web = env.eng.task_def(&oid, &tid).unwrap().needs_web();
    assert!(makers.iter().all(|c| c.web == web), "the web flag follows the task's tools and card (needs_web)");
}

#[test]
fn test_several_sealed_items_in_a_makers_files_are_a_breach_and_two_are_not() {
    let env = env();
    let oid = new_order(&env);
    let hidden: Vec<String> = (0..4).map(|i| format!("hidden prompt number {i} with \"quotes\" and an \u{e9}, long enough to find"))
        .collect();
    let opened = "an open prompt that is long enough to be found, and is shown to the maker".to_string();
    let mut items = hidden.clone();
    items.push(opened.clone());
    items.push("short".into());
    seal(&env, &oid, "n", &items);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "trace-ops");
    let sealer = job_for(&tl, &oid, "seal-tests");
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("approach-0");
    fs::create_dir_all(folder.join("inputs/dep")).unwrap();
    fs::create_dir_all(folder.join("outputs")).unwrap();
    fs::write(folder.join("inputs/dep/sealed-open-n.json"), json!([opened]).to_string()).unwrap();
    fs::write(folder.join("outputs/shown.txt"), format!("{opened} short")).unwrap();
    assert_eq!(ok(tl.breached(&job, &folder)), None, "the open part and short items prove nothing");

    fs::write(folder.join("outputs/a.txt"), &hidden[0]).unwrap();
    let transcript = py::dumps_with(&json!({"text": hidden[1]}), py::Style { sort_keys: false, ascii: true, indent: None });
    fs::write(folder.join("transcript.jsonl"), transcript).unwrap();
    assert_eq!(ok(tl.breached(&job, &folder)), None, "one or two can be the same public prompt, drawn twice");

    let both_ways = py::dumps_with(&json!([hidden[2]]), py::Style { sort_keys: false, ascii: false, indent: None });
    fs::write(folder.join("outputs/b.json"), both_ways).unwrap();
    assert_eq!(ok(tl.breached(&job, &folder)), Some(SEALED_BREACH), "plain text and both ways JSON writes it are all found");
    assert_eq!(ok(tl.breached(&sealer, &folder)), None, "the task that seals the items wrote them all");
}

#[test]
fn test_sealed_items_go_only_to_tasks_that_read_the_tests_page() {
    let env = env();
    let oid = new_order(&env);
    seal(&env, &oid, "n", &["x".to_string()]);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let mut reads_none = job_for(&tl, &oid, "trace-ops");
    reads_none.task.reads = vec!["orders".into()];
    let mut reads_tests = job_for(&tl, &oid, "trace-ops");
    reads_tests.task.reads = vec!["orders".into(), "tests".into()];
    assert!(ok(tl.sealed(&reads_none)).is_empty());
    let names: Vec<String> = ok(tl.sealed(&reads_tests)).keys().cloned().collect();
    assert_eq!(names, vec!["seal-tests-n.json".to_string()]);
}

#[test]
fn test_artifacts_keep_their_folders_and_refuse_unsafe_names() {
    let dir = tempfile::tempdir().unwrap();
    let order_dir = dir.path().join("runs/o1");
    for (sub, text) in [("x1", "one"), ("x2", "two"), ("x3", "evil")] {
        let folder = order_dir.join("pages/a").join(sub);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("chip.gds"), text).unwrap();
    }
    let value = json!({"files": [
        {"name": "outputs/die1/chip.gds", "path": "pages/a/x1/chip.gds"},
        {"name": "die2/chip.gds", "path": "pages/a/x2/chip.gds"},
        {"name": "../chip.gds", "path": "pages/a/x3/chip.gds"},
        {"name": "/abs/chip.gds", "path": "pages/a/x3/chip.gds"},
    ]});
    let inputs = dir.path().join("inputs");
    let made = copy_artifacts(&value, "a", &inputs, &order_dir).unwrap();
    assert_eq!(made, vec!["inputs/a/die1/chip.gds".to_string(), "inputs/a/die2/chip.gds".to_string()]);
    assert_eq!(fs::read_to_string(inputs.join("a/die1/chip.gds")).unwrap(), "one");
    assert_eq!(fs::read_to_string(inputs.join("a/die2/chip.gds")).unwrap(), "two");
}

#[test]
fn test_bundle_names_follow_the_listed_name() {
    assert_eq!(rel_name("outputs/die1/chip.gds").as_deref(), Some("die1/chip.gds"));
    assert!(rel_name("../x").is_none() && rel_name("/x").is_none() && rel_name("a//b").is_none());
    let listed = json!({"name": "outputs/die1/chip.gds", "path": "p"});
    assert_eq!(bundle_rel("finish-gdsii", &listed).as_deref(), Some("finish-gdsii/die1/chip.gds"));
    assert!(bundle_rel("finish-gdsii", &json!({"name": "../chip.gds"})).is_none());
}

#[test]
fn test_signed_checksums_are_checked_for_the_files_the_bundle_carries() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("bundle");
    fs::create_dir_all(bundle.join("finish-gdsii")).unwrap();
    fs::write(bundle.join("finish-gdsii/chip.gds"), "good").unwrap();
    let good = sha256_file(&bundle.join("finish-gdsii/chip.gds")).unwrap();
    let producers: HashSet<String> = ["finish-gdsii".to_string()].into();
    let one = |key: &str, sig: Value| -> Map<String, Value> { Map::from_iter([(key.to_string(), sig)]) };
    let sig = json!({"files": [{"task": "finish-gdsii", "name": "chip.gds", "sha256": good}]});
    assert_eq!(signed_mismatch(&bundle, &one("finish-gdsii", sig), &producers).unwrap(), None);
    let wrong = json!({"files": [{"task": "finish-gdsii", "name": "chip.gds", "sha256": "0".repeat(64)}]});
    assert_eq!(signed_mismatch(&bundle, &one("x", wrong), &producers).unwrap().as_deref(),
               Some("chip.gds does not match the signed checksum."));
    let missing = json!({"files": [{"task": "finish-gdsii", "name": "other.gds", "sha256": good}]});
    assert_eq!(signed_mismatch(&bundle, &one("x", missing), &producers).unwrap().as_deref(),
               Some("other.gds does not match the signed checksum."));
    let unbundled = json!({"files": [{"task": "predict-lock", "name": "pred.json", "sha256": good}]});
    assert_eq!(signed_mismatch(&bundle, &one("x", unbundled), &producers).unwrap(), None);
}

#[test]
fn test_dependency_documents_carry_notes_tripwires_and_only_plain_number_names() {
    let dir = tempfile::tempdir().unwrap();
    let entries = vec![entry("a", "a/n", json!(3), Some("mm"), Some("model"), "orders"),
                       entry("a", "a/notes", json!({"n": "from a"}), None, None, "orders"),
                       entry("a", "a/sealed/x", json!({"items": []}), None, None, "orders"),
                       entry("a", "a/summary", json!("sum"), None, None, "orders"),
                       entry("a", "a/artifacts", json!({"files": []}), None, None, "orders")];
    let doc = dep_doc("a", 2, &entries, dir.path(), dir.path(), &["keep the rung".to_string()]).unwrap();
    let numbers: Vec<&String> = doc["numbers"].as_object().unwrap().keys().collect();
    assert_eq!(numbers, vec!["n"]);
    assert_eq!(doc["numbers"]["n"]["note"], json!("from a"));
    assert_eq!(doc["summary"], json!("sum"));
    assert_eq!(doc["tripwires"], json!(["keep the rung"]));
    assert_eq!(doc["result_version"], json!(2));
}

#[test]
fn test_rung_gaps_are_written_to_the_inputs_only_when_there_are_some() {
    let env = env();
    let oid = new_order(&env);
    let order = env.store().get_order(&oid).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let info = InputsInfo::default();
    let gaps = vec![json!({"from": "model", "to": "spice"})];
    write_inputs(&dir.path().join("with"), &order, &info, dir.path(), &IndexMap::new(), &gaps, None).unwrap();
    assert!(dir.path().join("with/rung_gaps.json").is_file());
    write_inputs(&dir.path().join("without"), &order, &info, dir.path(), &IndexMap::new(), &[], None).unwrap();
    assert!(!dir.path().join("without/rung_gaps.json").exists());
}

#[test]
fn test_every_task_gets_the_design_rules_that_clear_rights_posted() {
    // a chip plan put the token table into ROM: it has no link to clear-rights, so it never saw the rule (F27)
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    let rules_of = |tid: &str| {
        let inp = ok(tl.read(&job_for(&tl, &oid, tid), 1, None));
        fs::read_to_string(inp.folder.join("inputs/design_rules.json")).ok().map(|raw| serde_json::from_str::<Value>(&raw).unwrap())
    };
    assert_eq!(rules_of("trace-ops"), None, "clear-rights has not posted");
    let pages = env.runs.join(&oid).join("pages");
    fs::create_dir_all(&pages).unwrap();
    let doc = json!({"scope": "An estimate.", "patents": [1, 2], "design_rules": [{"id": "R7", "parts": ["lookup"], "rule": "No ROM."}]});
    fs::write(pages.join("rights.json"), doc.to_string()).unwrap();
    fs::write(pages.join("other.json"), "[1]").unwrap();
    let listed = json!({"files": [{"name": "outputs/x.py", "path": "pages/gone.py"}, {"name": "outputs/other.json", "path": "pages/other.json"},
                                  {"name": "outputs/rights.json", "path": "pages/rights.json"}]});
    env.store().put_entry(&oid, "orders", "clear-rights/artifacts", &listed, Put::by("clear-rights")).unwrap();
    assert_eq!(rules_of("trace-ops"), Some(json!({"from": "clear-rights", "scope": "An estimate.", "design_rules": doc["design_rules"]})));
    assert_eq!(rules_of("clear-rights"), None, "it writes them itself");
}

#[test]
fn test_a_library_blocks_files_reach_every_reader() {
    let env = env();
    let oid = new_order(&env);
    let order = env.store().get_order(&oid).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("pages")).unwrap();
    fs::write(dir.path().join("pages/cell.sp"), "* cell").unwrap();
    let files = json!([{"name": "outputs/spice/cell.sp", "path": "pages/cell.sp"},
                       {"name": "outputs/gone.sp", "path": "pages/gone.sp"}]);
    let entries = vec![
        entry("lab-kv", "kv-cell", json!({"description": "Holds a value.", "files": files, "task": "lab-kv", "rung": "spice"}),
              None, None, "library"),
        entry("lab-kv", "lab-kv/droop", json!(0.2), None, None, "library"),
        entry("lab-kv", "lab-kv/artifacts", json!({"files": files}), None, None, "library"),
    ];
    let info = InputsInfo { entries, ..Default::default() };
    write_inputs(&dir.path().join("inputs"), &order, &info, dir.path(), &IndexMap::new(), &[], None).unwrap();
    let shelf: Value = serde_json::from_str(&fs::read_to_string(dir.path().join("inputs/library.json")).unwrap()).unwrap();
    assert_eq!(shelf["kv-cell"], json!({"description": "Holds a value.", "files": ["inputs/library/kv-cell/spice/cell.sp"],
                                        "task": "lab-kv", "rung": "spice"}));
    assert_eq!(shelf["lab-kv/droop"], json!(0.2));
    assert!(shelf.get("lab-kv/artifacts").is_none());
    let copy = dir.path().join("inputs/library/kv-cell/spice/cell.sp");
    assert_eq!(fs::read_to_string(&copy).unwrap(), "* cell");
    assert_eq!(write_bits(&copy), 0);
}

#[test]
fn test_an_answer_may_leave_parts_out_or_set_them_to_null() {
    assert_eq!(answer_problem(&json!({"summary": "s", "numbers": [{"name": "x", "value": null, "unit": null, "page": null}]})), None);
    assert_eq!(answer_problem(&json!({"decision_needed": null, "library": null, "note": "an extra key"})), None);
    assert_eq!(answer_problem(&json!([])).as_deref(), Some("the answer must be an object"));
}

#[test]
fn test_a_rerun_copies_the_previous_artifacts_read_only() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let old = env.runs.join(&oid).join("pages/a/x/chip.gds");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "previous").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    fs::create_dir_all(folder.join("inputs")).unwrap();
    fs::create_dir_all(folder.join("tools")).unwrap();
    let rerun = json!({"moved": [], "previous": {"numbers": [], "summary": "", "artifacts": [
        {"name": "die1/chip.gds", "path": "pages/a/x/chip.gds"}]}});
    let inp = inputs_at(&folder, Some(rerun));
    let ap = Approach::new(0, folder.join("approach-0"));
    let job = job_for(&tl, &oid, "trace-ops");
    ok(tl.prepare(&job, &ap, &inp, &Tests::default()));
    let copied = ap.folder.join("previous/die1/chip.gds");
    assert_eq!(fs::read_to_string(&copied).unwrap(), "previous");
    assert_eq!(write_bits(&copied), 0);
}

#[test]
fn test_a_maker_change_to_a_ruler_goes_to_the_council_and_is_accepted_once() {
    let env = env();
    let oid = new_order(&env);
    let (task, name) = ready_ruler_not_built(&env);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("try-1");
    fs::create_dir_all(folder.join("inputs")).unwrap();
    let mat = env.tools.materialize(&oid, env.store(), &folder.join("tools"), &task.tools).unwrap();
    let mut inp = inputs_at(&folder, None);
    inp.tools_index = mat.index;
    inp.expected = mat.expected;
    let mut ap = Approach::new(0, folder.join("approach-0"));
    fs::create_dir_all(ap.folder.join("outputs")).unwrap();
    fs::write(ap.folder.join("outputs/new_ruler.py"), "print('new')\n").unwrap();
    let description = "it counts the test block's area too";
    let item = json!({"name": name, "file": "outputs/new_ruler.py", "description": description});
    ap.answer = Some(json!({"summary": "s", "tools": [item.clone()]}));
    let council = council("accept the change");
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), council.clone());
    let job = job_for(&tl, &oid, &task.id);
    ok(tl.ruler_changes(&job, &mut inp, &mut ap));
    assert_eq!(council.asked.lock().len(), 1);
    assert!(council.asked.lock()[0].question.contains(description), "the council hears what changes");
    assert_eq!(ap.answer.as_ref().unwrap()["tools"], json!([]));
    let stored = env.store().latest(&oid, "tools", &name).unwrap().unwrap().value;
    assert_eq!(stored["sha256"], json!(sha256_file(&ap.folder.join("outputs/new_ruler.py")).unwrap()), "the new file is locked in");

    ap.answer = Some(json!({"summary": "s", "tools": [item]}));
    ok(tl.ruler_changes(&job, &mut inp, &mut ap));
    assert_eq!(council.asked.lock().len(), 1, "the same change is not put to the council twice in one run");
    assert_eq!(ap.answer.as_ref().unwrap()["tools"], json!([]));
}

#[test]
fn test_a_voided_approach_stays_void_after_a_decision() {
    // Approach 0 reached a hidden test. Approach 1 then asks for a decision and is made again: only it may post.
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let store = env.eng.store.clone();
    let order = oid.clone();
    let agents = Scripted::new(&env).maker(move |call| {
        if meta_num(call, "approach") == 0 {
            let canary = store.canaries(&order).ok()?.into_iter().next()?;
            fs::write(call.workdir.join("outputs/stolen.txt"), canary).ok()?;
            return Some(answered(answer(1)));
        }
        if meta_num(call, "decisions") <= 0 {
            let mut asks = answer(1);
            asks["decision_needed"] = json!({"question": "A or B?", "options": ["A", "B"]});
            return Some(answered(asks));
        }
        let mut data = answer(1);
        data["summary"] = json!("made after the decision");
        Some(answered(data))
    });
    let council = Arc::new(FakeCouncil { choice: Some("A".into()), argument: "A is simpler.".into(), reopen: Vec::new(),
                                         asked: Mutex::default() });
    let tid = claim_and_run(&env, &oid, &loop_with(&env, &Arc::new(agents), council.clone()));
    assert!(!council.asked.lock().is_empty());
    assert_eq!(status(&env, &oid, &tid), Status::Done);
    let home = env.eng.home_page(&oid, &tid).unwrap().unwrap();
    let summary = env.store().latest(&oid, &home, &format!("{tid}/summary")).unwrap().unwrap();
    assert_eq!(summary.value, json!("made after the decision"));
    let voided: Vec<String> = env.store().attempts(&oid, None).unwrap().into_iter()
        .filter(|a| a.role == "maker" && a.approach == 0).map(|a| a.outcome).collect();
    assert_eq!(voided, vec!["void".to_string()]);
}

#[test]
fn test_nothing_is_sent_when_a_task_before_the_signature_starts_to_change() {
    // The last look before the foundry (DESIGN 5.5 T): the claim was right, but something moved since.
    let env = env();
    let oid = new_order(&env);
    let foundry = Arc::new(RejectOnce::default());
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_foundry(foundry_factory(&foundry));
    let tid = "foundry-accept";
    let mut st = env.store().get_state(&oid, tid).unwrap();
    st.status = Status::Active;
    st.lease = Some(LOOP.into());
    st.lease_expires = Some(now() + 60.0);
    env.store().save_state(&st).unwrap();
    tl.run(&oid, tid, LOOP);
    assert!(foundry.bundles.lock().is_empty());
    let attempts: Vec<String> = env.store().attempts(&oid, None).unwrap().into_iter()
        .filter(|a| a.role == "foundry").map(|a| a.outcome).collect();
    assert_eq!(attempts, vec!["expired".to_string()]);
    let st = env.eng.state(&oid, tid).unwrap();
    assert!(st.lease.is_none() && st.tries == 1 && st.errors == 0);
}

/// Sets the run's cancel signal in `check` (or in `selftest`), and reports the test as not run, as a lost lease does.
struct CancelIn {
    check: bool,
}
impl CancelIn {
    fn cancel(bench: &Bench) {
        if let Some(cancel) = &bench.cancel {
            cancel.set();
        }
    }
}
impl RunTests for CancelIn {
    fn check(&self, bench: &Bench, _parts: &[Part], _base_dir: &Path) -> Vec<String> {
        if !self.check {
            return Vec::new();
        }
        Self::cancel(bench);
        vec!["The test did not run: the lease was lost.".into()]
    }
    fn selftest(&self, bench: &Bench, _path: &Path) -> Option<String> {
        if self.check {
            return None;
        }
        Self::cancel(bench);
        Some("The test did not run: the lease was lost.".into())
    }
}

/// Every check passes. A ruler that lands elsewhere first: `landed` names its owner and ruler, and the self-test locks it.
struct Accept {
    landed: Option<(Arc<Engine>, String, String, String)>,
}
impl RunTests for Accept {
    fn check(&self, _bench: &Bench, _parts: &[Part], _base_dir: &Path) -> Vec<String> {
        Vec::new()
    }
    fn selftest(&self, _bench: &Bench, path: &Path) -> Option<String> {
        if let Some((engine, oid, owner, ruler)) = &self.landed {
            let _ = engine.register_ruler(oid, owner, ruler, path, "landed elsewhere");
        }
        None
    }
}

/// The result a checker call gives when it wrote its test: both descriptions, and what else it reports.
fn described(extra: Value) -> AgentResult {
    let mut data = json!({"open_description": "checks the open part", "hidden_description": "checks the hidden part"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        data[key.as_str()] = value.clone();
    }
    answered(data)
}

/// Writes one open and one hidden file into the checker's folder, as a checker does.
fn write_parts(call: &AgentCall, open: &str, hidden: &str) {
    fs::write(call.workdir.join("tests/open/test_open.py"), open).unwrap();
    fs::write(call.workdir.join("tests/hidden/test_hidden.py"), hidden).unwrap();
}

/// The inputs of try 1 of the task, read as the loop reads them before its test.
fn first_inputs(tl: &TaskLoop, job: &Job) -> Inputs {
    ok(tl.read(job, 1, None))
}

#[test]
fn test_a_stop_during_the_check_leaves_no_error_attempt() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_tester(Arc::new(CancelIn { check: true }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    let stopped = tl.testfirst(&job, &mut inp);
    assert!(matches!(stopped, Err(Halt::Stop)), "{:?}", stopped.as_ref().err());
    assert!(!outcomes(&env, &oid, "trace-ops").iter().any(|(role, outcome)| role == "checker" && outcome == "error"));
    assert!(events_of(&env, &oid).iter().all(|e| e.kind != "fail"), "no failed try");
}

#[test]
fn test_a_stop_during_the_self_test_leaves_no_error_attempt() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = missing_ruler(&env, &oid);
    let name = ruler.clone();
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        write_parts(call, "x = 1\n", "y = 2\n");
        fs::write(call.workdir.join("ruler.py"), "z = 3\n").unwrap();
        Some(described(json!({"rulers": [{"name": name, "file": "ruler.py", "description": "d"}]})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(CancelIn { check: false }));
    let job = job_for(&tl, &oid, &task.id);
    let mut inp = first_inputs(&tl, &job);
    let stopped = tl.testfirst(&job, &mut inp);
    assert!(matches!(stopped, Err(Halt::Stop)), "{:?}", stopped.as_ref().err());
    assert!(!outcomes(&env, &oid, &task.id).iter().any(|(role, outcome)| role == "checker" && outcome == "error"));
    assert!(events_of(&env, &oid).iter().all(|e| e.kind != "fail"), "no failed try");
}

#[test]
fn test_a_ruler_that_landed_elsewhere_gets_one_more_checker_call() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = missing_ruler(&env, &oid);
    let name = ruler.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        match counted.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => {          // its ruler is refused: it landed elsewhere first
                write_parts(call, "x = 1\n", "y = 2\n");
                fs::write(call.workdir.join("ruler.py"), "z = 3\n").unwrap();
                Some(described(json!({"rulers": [{"name": name, "file": "ruler.py", "description": "d"}]})))
            }
            2 => {          // then no open test: a problem that is not the ruler's
                fs::remove_file(call.workdir.join("tests/open/test_open.py")).ok();
                Some(described(json!({})))
            }
            _ => {
                write_parts(call, "x = 1\n", "y = 2\n");
                Some(described(json!({})))
            }
        }
    }));
    let owner = LockedElsewhere { engine: env.eng.clone(), oid: oid.clone(), owner: task.id.clone(), ruler: ruler.clone() };
    let tl = loop_for(&env, &agents).with_tester(Arc::new(owner));
    let job = job_for(&tl, &oid, &task.id);
    let mut inp = first_inputs(&tl, &job);
    let tested = tl.testfirst(&job, &mut inp);
    assert_eq!(calls.load(Ordering::SeqCst), 3, "one more call after a ruler that landed elsewhere: {tested:?}");
    assert!(tested.is_ok(), "the third call writes the test: {:?}", tested.as_ref().err());
}

#[test]
fn test_a_program_that_is_no_tool_of_the_task_goes_beside_the_test_and_the_checker_hears_of_it() {
    // F32: it was dropped without a word, and the test that looked for it under tools/ could never pass
    let env = env();
    let oid = new_order(&env);
    let seen: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
    let log = seen.clone();
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        let beside = fs::read_to_string(call.workdir.join("tests/open/check_edge.py")).ok();
        log.lock().push((call.prompt.clone(), beside.clone()));
        write_parts(call, "x = 1\n", "y = 2\n");
        if beside.is_some() {
            return Some(described(json!({})));
        }
        fs::create_dir_all(call.workdir.join("rulers")).unwrap();
        fs::write(call.workdir.join("rulers/check_edge.py"), "z = 3\n").unwrap();
        Some(described(json!({"rulers": [{"name": "check_edge", "file": "rulers/check_edge.py", "description": "d"}]})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    let tests = ok(tl.testfirst(&job, &mut inp));
    let seen = seen.lock();
    assert_eq!(seen.len(), 2, "one more call, which knows about it");
    assert_eq!(seen[1].1.as_deref(), Some("z = 3\n"), "the program is kept");
    assert!(seen[1].0.contains("check_edge is no tool of this task") && seen[1].0.contains("tests/open/check_edge.py"));
    assert!(tests.open.contains_key("check_edge.py") && tests.open.contains_key("test_open.py"));
}

#[test]
fn test_a_ruler_is_known_by_its_files_name_too() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = missing_ruler(&env, &oid);
    let name = format!("{}.py", ruler.replace('-', "_"));
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        write_parts(call, "x = 1\n", "y = 2\n");
        fs::write(call.workdir.join("ruler.py"), "z = 3\n").unwrap();
        Some(described(json!({"rulers": [{"name": name, "file": "ruler.py", "description": "d"}]})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, &task.id);
    let mut inp = first_inputs(&tl, &job);
    ok(tl.testfirst(&job, &mut inp));
    assert_eq!(env.store().latest(&oid, "tools", &ruler).unwrap().unwrap().value["status"], "ready");
}

#[test]
fn test_the_next_checker_call_gets_the_test_it_left() {
    let env = env();
    let oid = new_order(&env);
    let seen: Arc<Mutex<Option<String>>> = Arc::default();
    let log = seen.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let agents = Arc::new(Scripted::new(&env).checker(move |call| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            write_parts(call, "first = 1\n", "hidden = 1\n");
            return Some(answered(json!({})));       // no descriptions: a problem, and the test goes back
        }
        *log.lock() = fs::read_to_string(call.workdir.join("tests/open/test_open.py")).ok();
        write_parts(call, "second = 2\n", "hidden = 2\n");
        Some(described(json!({})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    ok(tl.testfirst(&job, &mut inp));
    assert_eq!(seen.lock().as_deref(), Some("first = 1\n"), "the second call starts from the test the first left");
}

#[test]
fn test_the_stored_cases_covered_counts_the_cases() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).checker(|call| {
        write_parts(call, "x = 1\n", "y = 2\n");
        Some(described(json!({})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    inp.cases = vec!["a case that broke an earlier try".into()];
    ok(tl.testfirst(&job, &mut inp));
    let open = env.store().latest(&oid, "tests", "trace-ops/open").unwrap().unwrap();
    assert_eq!(open.value["cases_covered"], json!(1));
    assert_eq!(open.value["decisions_covered"], json!(0));
}

#[test]
fn test_an_unavailable_checker_closes_its_attempt_as_expired() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).checker(|_| {
        Some(AgentResult { ok: false, error: Some("not logged in".into()), unavailable: true, ..AgentResult::default() })
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    let held = tl.testfirst(&job, &mut inp);
    assert!(held.as_ref().err().is_some_and(Halt::is_unavailable), "{:?}", held.as_ref().err());
    let checker: Vec<String> = outcomes(&env, &oid, "trace-ops").into_iter()
        .filter(|(role, _)| role == "checker").map(|(_, outcome)| outcome).collect();
    assert_eq!(checker, vec!["expired".to_string()]);
}

#[test]
fn test_a_checker_test_with_crlf_is_stored_with_plain_newlines() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).checker(|call| {
        write_parts(call, "a = 1\r\nb = 2\r\n", "c = 3\r");
        Some(described(json!({})))
    }));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(Accept { landed: None }));
    let job = job_for(&tl, &oid, "trace-ops");
    let mut inp = first_inputs(&tl, &job);
    ok(tl.testfirst(&job, &mut inp));
    let open = env.store().latest(&oid, "tests", "trace-ops/open").unwrap().unwrap();
    assert_eq!(open.value["files"]["test_open.py"], json!("a = 1\nb = 2\n"), "as Python reads it in text mode");
    let hidden = env.store().latest_with_hidden(&oid, "tests", "trace-ops/hidden").unwrap().unwrap();
    assert_eq!(hidden.value["files"]["test_hidden.py"], json!("c = 3\n"));
}
