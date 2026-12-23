//! The rules of a task's loop, ported from tests/test_taskloop.py (lines 517 to 1060): transcripts, denials and voids, the
//! council, rulers, holds, seals, bundles and files. Each test drives the loop with dry-run agents (see testkit).

use super::testkit::*;
use super::{BREACH, P8_BREACH, RunTests};
use factory_agents::council::{Decide, Question};
use factory_agents::testrun::{Bench, Part};
use factory_core::Result;
use factory_core::contracts::{AgentCall, AgentResult, OrderStatus, Status, TaskDef, WEB_TOOLS, MAX_COUNCILS_PER_RUN};
use factory_core::store::{Find, Put};
use factory_core::util::now;
use factory_engine::Engine;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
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
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents).with_tester(Arc::new(FailingSelftest));
    assert!(drive(&env, &oid, &tl, || agents.role_calls("checker").iter().any(|c| meta_num(c, "problems") > 0), 500));
    let rulers = env.store().entries(&oid, "tools", Find::default()).unwrap();
    assert!(rulers.iter().all(|e| e.value["ruler"] != json!(true)), "a ruler that fails its self-test is not registered");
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
}

#[test]
fn test_a_refused_ruler_says_it_now_exists_and_the_checker_is_asked_again() {
    let env = env();
    let oid = new_order(&env);
    let (task, ruler) = ready_ruler_not_built(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tester = LockedElsewhere { engine: env.eng.clone(), oid: oid.clone(), owner: task.id.clone(), ruler: ruler.clone() };
    let tl = loop_for(&env, &agents).with_tester(Arc::new(tester));
    assert!(drive(&env, &oid, &tl, || agents.role_calls("checker").iter().any(|c| c.prompt.contains("now exists. Use tools/")), 500));
}

/// The first (task, ruler) pair of the blueprint: the task lists a ruler it does not build, and the ruler has a built-in file.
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
