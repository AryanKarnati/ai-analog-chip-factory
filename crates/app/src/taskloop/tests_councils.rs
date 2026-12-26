//! The councils, the money, the bundle and the closing council of the task loop, ported from tests/test_taskloop.py (DESIGN §5.3,
//! §5.5 A, G, P, T, rounds 7 and 8). Each test has the Python test's name. Where Python put a fake in place of one of the
//! loop's own steps, the test uses the real step and the state it reads.

use super::fence::scrub_transcript;
use super::judge::whole;
use super::outside::PREDICTIONS_CHANGED;
use super::testkit::*;
use super::{Approach, BREACH, Extra, Inputs, Mark, Outcome, REJECTED_AGAIN, RunTests, Runner, Tests};
use factory_agents::testrun::{Bench, Files, Part};
use factory_core::contracts::{AgentCall, AgentResult, InputsInfo, MAX_COUNCILS_PER_RUN, OrderStatus, Status, TestOutcome};
use factory_core::store::Put;
use factory_core::util::sha256_hex;
use factory_engine::Engine;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A council that always says the same choice, with this argument and these reopened tasks.
fn council_with(choice: Option<&str>, argument: &str, reopen: &[&str]) -> Arc<FakeCouncil> {
    Arc::new(FakeCouncil { choice: choice.map(Into::into), argument: argument.into(),
                           reopen: reopen.iter().map(|r| r.to_string()).collect(), asked: Mutex::default() })
}

/// The try number of a call (its meta), 0 when there is none.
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

/// The inputs of one try, with its folder and the folders a try needs. The decisions are the task's stored ones.
fn inputs_in(folder: PathBuf, rerun: Option<Value>, decisions: Vec<Value>) -> Inputs {
    for sub in ["inputs", "tools"] {
        fs::create_dir_all(folder.join(sub)).unwrap();
    }
    Inputs { n: 1, folder, info: InputsInfo::default(), tools_index: json!({}), expected: IndexMap::new(), cases: vec![],
             hint: None, rerun, decisions, sealed: Files::new(), repairs: 0 }
}

fn put_file(path: PathBuf, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A number's put, by this author, with the model rung.
fn model_by(author: &str) -> Put<'_> {
    Put { rung: Some("model"), ..Put::by(author) }
}

/// The closing task's question, as the council is asked it.
fn closing_question(env: &Env, oid: &str) -> String {
    let council = env.eng.task_def(oid, "predict-lock").unwrap().council.unwrap_or_default();
    format!("The result passed its test. The blueprint says: {council} What do you recommend?")
}

/// An approach that won the test, with this answer.
fn winner_with(folder: &Path, answer: Value) -> Approach {
    let mut winner = Approach::new(0, folder);
    winner.answer = Some(answer);
    winner.summary = "s".into();
    winner
}

/// A lab task that trace-ops asked for, on this loop's lease, out of money.
fn lab_job(env: &Env, oid: &str) -> String {
    let key = env.eng.open_request(oid, "trace-ops", "tool", "A GPU", "To measure tokens/J.", None).unwrap();
    let lab = env.store().latest(oid, "requests", &key).unwrap().unwrap().value["lab_task"].as_str().unwrap().to_string();
    take(env, oid, &lab);
    let mut st = env.store().get_state(oid, &lab).unwrap();
    st.cap_usd = 0.0;                      // the budget is used up: every try fails at once
    env.store().save_state(&st).unwrap();
    lab
}

#[test]
fn test_a_council_after_the_retries_gets_what_each_choice_does_and_the_last_report() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let fake = council_with(Some("more budget"), "Try again with more budget.", &[]);
    let agents = Arc::new(Scripted::new(&env).maker(|call| (try_of(call) == 1).then(wrong)));
    claim_and_run(&env, &oid, &loop_with(&env, &agents, fake.clone()));

    let asked = fake.asked.lock();
    let context = &asked[0].context;
    for line in ["- more budget: the task's spend cap doubles, and it gets two more tries.",
                 "- park the order: everything stops until a person resumes it."] {
        assert!(context.contains(line), "{line} is in the context");
    }
    let (choices, report) = (context.find("WHAT EACH CHOICE DOES").unwrap(), context.find("THE MAKER'S REPORT").unwrap());
    assert!(choices < report);
    assert!(context.split("THE MAKER'S REPORT").nth(1).is_some_and(|rest| rest.contains("scripted answer")),
            "the last maker's summary is the report");
}

#[test]
fn test_a_council_on_a_makers_question_does_not_get_what_each_choice_does() {
    let env = env();
    let oid = new_order(&env);
    let fake = council_with(Some("go left"), "Try again with more budget.", &[]);
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        (try_of(call) == 1).then(|| asking("Which way?", &["go left", "go right"]))
    }));
    claim_and_run(&env, &oid, &loop_with(&env, &agents, fake.clone()));
    let asked = fake.asked.lock();
    assert!(!asked.is_empty() && asked.iter().all(|c| !c.context.contains("WHAT EACH CHOICE DOES")));
}

#[test]
fn test_the_make_after_a_makers_question_has_the_money_for_it() {
    // the maker that asks uses up nearly all of its task's money (F26)
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        let asked = call.prompt.contains("Left is cheaper.");
        (!asked).then(|| AgentResult { cost_usd: 4.0, ..asking("Which way?", &["go left", "go right"]) })
    }));
    let tl = loop_with(&env, &agents, council_with(Some("go left"), "Left is cheaper.", &[]));
    let tid = env.eng.claim(&oid, LOOP).unwrap().unwrap();
    let mut st = env.eng.state(&oid, &tid).unwrap();
    st.cap_usd = st.spent_usd + 4.1;
    env.store().save_state(&st).unwrap();
    tl.run(&oid, &tid, LOOP);
    let calls = agents.calls.lock();
    let makes: Vec<f64> = calls.iter().filter(|c| c.role == "maker").filter_map(|c| c.max_budget_usd).collect();
    assert!(makes.len() >= 2 && makes[1] > 5.9, "what each make could spend: {makes:?}");
}

#[test]
fn test_a_council_that_says_park_the_order_stops_the_order_at_once() {
    let env = env();
    let oid = new_order(&env);
    let fake = council_with(Some("park the order (tripwire)"), "The tripwire came true.", &[]);
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        (try_of(call) == 1).then(|| asking("Park, or loosen the rule?", &["park the order (tripwire)", "go on"]))
    }));
    let tid = claim_and_run(&env, &oid, &loop_with(&env, &agents, fake.clone()));
    let order = env.store().get_order(&oid).unwrap().unwrap();
    assert_eq!(order.status, OrderStatus::Parked);
    assert_eq!(order.note.as_deref(), Some("The tripwire came true."));
    assert_eq!(agents.calls.lock().len(), 2, "one checker and one maker, and no call after the council parked the order");
    assert_ne!(status(&env, &oid, &tid), Status::Done);
}

#[test]
fn test_a_maker_that_hands_the_foundry_the_same_rejected_files_fails_before_any_test() {
    let env = env();
    let oid = new_order(&env);
    let tid = "foundry-accept";
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        // the maker writes the same file again: it is the file the foundry rejected
        put_file(call.workdir.join("outputs").join("chip.gds"), b"same");
        let data = json!({"summary": "made again", "numbers": [], "artifacts": ["chip.gds"], "tools": [], "journal": [],
                          "requests": [], "decision_needed": null});
        Some(AgentResult { ok: true, data: Some(data), text: "scripted".into(), ..AgentResult::default() })
    }));
    let tl = loop_for(&env, &agents);
    let job = job_for(&tl, &oid, tid);
    let folder = env.runs.join(&oid).join("tasks").join(tid).join("try-1-abc123");
    let rerun = json!({"moved": [], "reopened": [{"by": "foundry-accept", "argument": "The seal ring is open."}],
                       "previous": {"numbers": [], "summary": "", "artifacts": [
                           {"name": "chip.gds", "path": "pages/x/chip.gds", "sha256": sha256_hex(b"same")}]}});
    let inp = inputs_in(folder.clone(), Some(rerun), vec![]);
    let mut ap = Approach::new(0, folder.join("approach-0"));
    ok(tl.make_one(&job, &inp, &mut ap, &Tests::default(), 1.0));

    assert_eq!(ap.mark, Mark::Error);
    assert_eq!(ap.case.as_deref(), Some(format!("{REJECTED_AGAIN}The seal ring is open.").as_str()));
    assert!(ap.answer.is_none(), "the rejected files are not kept as an answer (round 6)");
}

#[test]
fn test_a_maker_answer_that_leaves_parts_out_is_filled_in_before_any_test() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|_| Some(AgentResult {
        ok: true, data: Some(json!({"summary": "made", "numbers": null, "artifacts": []})), ..AgentResult::default()
    })));
    let tl = loop_for(&env, &agents);
    let job = job_for(&tl, &oid, "foundry-accept");
    let folder = env.runs.join(&oid).join("tasks").join("foundry-accept").join("try-1-abc123");
    let inp = inputs_in(folder.clone(), None, vec![]);
    let mut ap = Approach::new(0, folder.join("approach-0"));
    ok(tl.make_one(&job, &inp, &mut ap, &Tests::default(), 1.0));

    assert_eq!(ap.mark, Mark::Running);
    let filled = ap.answer.clone().expect("the answer is kept");
    assert_eq!(filled["library"], json!([]));
    assert_eq!(filled["seal"], json!([]));
    assert_eq!(filled["numbers"], json!([]));
    assert_eq!(filled["requests"], json!([]));
}

#[test]
fn test_a_file_listed_as_an_artifact_and_in_a_library_block_is_copied_to_previous_once() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_for(&env, &agents);
    put_file(env.runs.join(&oid).join("pages/a/x/chip.gds"), b"artifact");
    put_file(env.runs.join(&oid).join("pages/lib/y/chip.gds"), b"library");
    env.store().put_entry(&oid, "library", "chip-block", &json!({
        "description": "a block", "task": "lib-task", "rung": "lab",
        "files": [{"name": "chip.gds", "path": "pages/lib/y/chip.gds", "sha256": "x", "bytes": 7}]}),
        Put::by("lib-task")).unwrap();
    // the library block is offered to lib-task: the job is cost-schedule's, under that task's name
    let mut job = job_for(&tl, &oid, "cost-schedule");
    job.task.id = "lib-task".into();
    let rerun = json!({"moved": [], "previous": {"numbers": [], "summary": "", "artifacts": [
        {"name": "chip.gds", "path": "pages/a/x/chip.gds"}]}});
    let inp = inputs_in(env.dir.path().join("try-1"), Some(rerun), vec![]);
    let ap = Approach::new(0, inp.folder.join("approach-0"));
    ok(tl.prepare(&job, &ap, &inp, &Tests::default()));
    assert_eq!(fs::read(ap.folder.join("previous").join("chip.gds")).unwrap(), b"artifact",
               "the artifact comes first and wins");
}

#[test]
fn test_a_void_in_front_does_not_hide_the_case_a_test_found_in_the_next_approach() {
    let env = env_with(|s| s.approaches = 2, |_| {});
    let oid = new_order(&env);
    let (eng, order) = (env.eng.clone(), oid.clone());
    let agents = Arc::new(Scripted::new(&env).maker(move |call| {
        if try_of(call) != 1 {
            return None;
        }
        if approach_of(call) == 0 {          // a breach: void, and it comes first
            // the canary is made for the maker's run, so it is read when the run starts
            let canary = eng.store.canaries(&order).unwrap()[0].clone();
            fs::create_dir_all(&call.workdir).unwrap();
            fs::write(call.workdir.join("transcript.txt"), format!("ran: {canary}\n")).unwrap();
            return Some(answered(answer(1)));
        }
        Some(wrong())                         // a real case: the test fails it
    }));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let case = env.store().latest(&oid, "tests", &format!("{tid}/case/1")).unwrap();
    let case = case.expect("the real case of the next approach is kept");
    assert!(!case.value["case"].as_str().unwrap_or_default().contains(BREACH), "the real case of the next approach is kept");
    assert_eq!(status(&env, &oid, &tid), Status::Done);
}

#[test]
fn test_the_closing_council_sits_once_and_the_result_is_posted_either_way() {
    let env = env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "predict-lock");
    let fake = council_with(Some("change something first"), "Try again with more budget.", &[]);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone());
    assert!(drive(&env, &oid, &tl, || status(&env, &oid, "predict-lock") == Status::Done, 100));

    let asked = fake.asked.lock();
    let closing: Vec<&Asked> = asked.iter().filter(|c| c.question.starts_with("The result passed its test.")).collect();
    assert_eq!(closing.len(), 1);
    assert_eq!(closing[0].options, ["recommend tapeout", "change something first"]);
    assert!(closing[0].context.contains("To change something first, vote for that and list the tasks to reopen."));
    let choices: Vec<String> = env.eng.decisions(&oid, "predict-lock").unwrap().iter()
        .map(|d| d["choice"].as_str().unwrap_or_default().to_string()).collect();
    assert_eq!(choices, ["change something first"]);
}

#[test]
fn test_the_closing_council_is_owed_a_sitting_only_when_it_names_what_has_to_change() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    let winner = winner_with(env.dir.path(), answer(1));
    let cases: [(&str, Vec<&str>, bool); 3] = [("change something first", vec![], false),
                                              ("recommend tapeout", vec!["pad-ring"], false),
                                              ("change something first", vec!["pad-ring"], true)];
    for (choice, named, owed) in cases {
        let tl = loop_with(&env, &agents, council_with(Some(choice), "a", &named));
        let job = job_for(&tl, &oid, "predict-lock");
        assert!(ok(tl.closed_by_council(&job, &winner, false)));
        assert_eq!(env.eng.state(&oid, "predict-lock").unwrap().sit_owed, owed, "{choice} {named:?}");
    }
}

#[test]
fn test_a_held_result_keeps_a_recommendation_but_sits_again_after_a_change() {
    let env = env();
    let oid = new_order(&env);
    let fake = council_with(Some("recommend tapeout"), "Try again with more budget.", &[]);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone());
    let job = job_for(&tl, &oid, "predict-lock");
    let winner = winner_with(env.dir.path(), json!({"numbers": []}));
    let question = closing_question(&env, &oid);
    let tapeout = json!({"question": question, "choice": "recommend tapeout", "argument": "ok"});
    env.eng.apply_decision(&oid, "predict-lock", &tapeout).unwrap();
    assert!(ok(tl.closed_by_council(&job, &winner, true)));
    assert!(fake.asked.lock().is_empty(), "a recommendation that still holds is not asked again");

    let change = json!({"question": question, "choice": "change something first", "argument": "x"});
    env.eng.apply_decision(&oid, "predict-lock", &change).unwrap();
    assert!(ok(tl.closed_by_council(&job, &winner, true)));
    assert_eq!(fake.asked.lock().len(), 1, "after a change the council sits again");
}

#[test]
fn test_from_the_fourth_council_that_reopened_tasks_on_the_reopen_list_is_empty() {
    // assemble-chip has a result, so a council that reopens it makes it stale: the fourth council reopens nothing
    let env = env();
    let (fourth, first) = (new_order(&env), new_order(&env));
    for oid in [&fourth, &first] {
        fast_forward(&env, oid, "predict-lock");
    }
    let question = closing_question(&env, &fourth);
    for _ in 0..3 {
        env.store().add_council(&fourth, "predict-lock", &json!({"question": question, "choice": "change something first",
                                                                "reopen": ["assemble-chip"]})).unwrap();
    }
    let winner = winner_with(env.dir.path(), json!({"numbers": []}));
    for (oid, expect_stale) in [(&fourth, false), (&first, true)] {
        let fake = council_with(Some("change something first"), "Try again with more budget.", &["assemble-chip"]);
        let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake);
        let job = job_for(&tl, oid, "predict-lock");
        assert!(ok(tl.closed_by_council(&job, &winner, false)));
        let reopened = env.eng.state(oid, "assemble-chip").unwrap().stale;
        assert_eq!(reopened, expect_stale, "order {oid}: the reopen list is empty from the fourth council on");
    }
}

#[test]
fn test_the_cap_council_reads_the_runner_up_and_its_stage_money() {
    let env = env();
    let oid = new_order(&env);
    env.eng.apply_decision(&oid, "survey-prior", &json!({"question": "Which way?", "choice": "x", "argument": "a",
                                                        "runner_up": "the second way"})).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "survey-prior");
    // the stage's money: survey-prior has spent $2.00, and a task of the stage posted a $5.00 cap
    let mut st = env.store().get_state(&oid, "survey-prior").unwrap();
    st.spent_total_usd = 2.0;
    env.store().save_state(&st).unwrap();
    let home = env.eng.home_page(&oid, "survey-prior").unwrap().unwrap();
    env.store().put_entry(&oid, &home, &format!("survey-prior/spend_cap_{}_usd", job.task.stage), &json!(5.0),
                          Put::by("survey-prior")).unwrap();

    let context = ok(tl.context(&job, Extra { choices: true, ..Extra::default() }));
    assert!(context.contains("The runner-up kept earlier: the second way (for survey-prior: Which way?)."));
    assert!(context.contains("Its stage has spent $2.00 of its $5.00 cap."));
    assert!(!ok(tl.context(&job, Extra::default())).contains("The runner-up kept earlier"));
}

#[test]
fn test_a_task_spends_no_more_than_its_money_left() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "survey-prior");
    let set_cap = |cap: f64| {
        let mut st = env.store().get_state(&oid, "survey-prior").unwrap();
        st.cap_usd = cap;
        env.store().save_state(&st).unwrap();
    };
    set_cap(0.5);
    assert_eq!(ok(tl.budget(&job)), 0.5);
    set_cap(0.0);
    assert_eq!(ok(tl.budget(&job)), 0.01, "a call is never sent with less than a cent");
}

#[test]
fn test_the_measure_council_sets_the_margin_once_before_any_test_and_only_for_its_cards() {
    let env = env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "set-targets");
    let fake = council("10%");
    let agents = Arc::new(Scripted::new(&env));
    let tl = loop_with(&env, &agents, fake.clone());
    assert!(drive(&env, &oid, &tl, || status(&env, &oid, "set-targets") == Status::Done, 100));
    {
        let asked = fake.asked.lock();
        let margin: Vec<&Asked> = asked.iter().filter(|c| c.question.contains("the council's margin")).collect();
        assert_eq!(margin.len(), 1);
        assert_eq!(margin[0].options, ["5%", "10%", "20%", "30%", "50%", "100%"]);
        assert!(margin[0].question.starts_with("The blueprint's test for this task says: \"Every target clears"));
    }
    assert!(agents.role_calls("checker").iter().any(|c| c.prompt.contains("10%")), "the checker's prompt holds the number");

    let job = job_for(&tl, &oid, "set-targets");
    let mut inp = inputs_in(env.dir.path().join("try-1"), None, env.eng.decisions(&oid, "set-targets").unwrap());
    assert!(ok(tl.measure_council(&job, &mut inp)));
    let again = fake.asked.lock().iter().filter(|c| c.question.contains("the council's margin")).count();
    assert_eq!(again, 1, "a rerun does not ask again");
}

#[test]
fn test_a_card_without_the_council_words_has_no_such_council() {
    let env = env();
    let oid = new_order(&env);
    let fake = council("10%");
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone());
    let job = job_for(&tl, &oid, "survey-prior");
    let mut inp = inputs_in(env.dir.path().join("try-1"), None, vec![]);
    assert!(ok(tl.measure_council(&job, &mut inp)));
    assert!(fake.asked.lock().is_empty());
}

#[test]
fn test_a_measure_council_without_quorum_stops_the_run() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_with(&env, &Arc::new(Scripted::new(&env)), council_that(None, &[]));
    let job = job_for(&tl, &oid, "allow-round");
    let mut inp = inputs_in(env.dir.path().join("try-1"), None, vec![]);
    assert!(!ok(tl.measure_council(&job, &mut inp)));
}

#[test]
fn test_the_bundle_carries_the_locked_predictions_in_its_manifest() {
    let env = env_with(|_| {}, |sim| sim["fail"]["outside"] = json!(0.0));
    let oid = new_order(&env);
    fast_forward(&env, &oid, "foundry-accept");
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "foundry-accept");
    let bundle = env.runs.join(&oid).join("tasks").join("foundry-accept").join("bundle-pred");
    ok(tl.build_bundle(&job, &bundle));

    let predictions: Value = serde_json::from_str(&fs::read_to_string(bundle.join("predictions.json")).unwrap()).unwrap();
    assert_eq!(predictions["predict-lock"]["task"], "predict-lock");
    let manifest: Value = serde_json::from_str(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap();
    assert!(manifest.get("predictions.json").is_some());
}

#[test]
fn test_predictions_that_moved_after_the_signature_are_not_sent() {
    let env = env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "foundry-accept");
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "foundry-accept");
    // the signature covered predict-lock at version 0; it is at version 1 now
    let signed = json!({"sign-tapeout": {"covers": {"predict-lock": 0}}});
    let (predictions, changed) = ok(tl.predictions(&job, signed.as_object().unwrap(), &HashSet::new()));
    assert!(predictions.is_empty() && changed, "a prediction that moved after the signature is not sent");
    assert_eq!(PREDICTIONS_CHANGED, "The predictions changed after the signature.");
}

#[test]
fn test_a_bundle_whose_predictions_moved_after_the_signature_is_never_submitted() {
    let env = env_with(|_| {}, |sim| sim["fail"]["outside"] = json!(0.0));
    let oid = new_order(&env);
    fast_forward(&env, &oid, "foundry-accept");
    // the signature covered predict-lock at version 0: it moved after the signature
    let signed = env.store().latest(&oid, "orders", "sign-tapeout/signature").unwrap().expect("the tapeout is signed");
    let mut moved = signed.value.clone();
    moved["covers"]["predict-lock"] = json!(0);
    env.store().put_entry(&oid, "orders", "sign-tapeout/signature", &moved, Put::by(&signed.author)).unwrap();

    let foundry = Arc::new(RejectOnce::default());
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_foundry(foundry_factory(&foundry));
    let foundry_attempted = || env.store().attempts(&oid, None).unwrap().iter().any(|a| a.role == "foundry");
    assert!(drive(&env, &oid, &tl, foundry_attempted, 100));
    assert!(foundry.bundles.lock().is_empty(), "nothing is sent to the foundry");
    let attempts = env.store().attempts(&oid, None).unwrap();
    let at_foundry: Vec<_> = attempts.iter().filter(|a| a.role == "foundry").collect();
    assert_eq!(at_foundry.len(), 1);
    assert_eq!(at_foundry[0].outcome, "fail");
    assert_eq!(at_foundry[0].summary, PREDICTIONS_CHANGED);
}

#[test]
fn test_a_try_of_a_task_that_reads_the_orders_page_gets_all_numbers_in_its_inputs() {
    let env = env();
    let oid = new_order(&env);
    env.store().put_entry(&oid, "orders", "other/alpha", &json!(1.5), Put { rung: Some("model"), ..Put::by("other") }).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "cost-schedule");
    let inp = ok(tl.read(&job, 1, None));
    let text = fs::read_to_string(inp.folder.join("inputs").join("all_numbers.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(),
               json!({"other/alpha": {"value": 1.5, "unit": null, "rung": "model"}}));
}

#[test]
fn test_a_council_that_chooses_the_fallback_lets_a_requested_lab_task_go() {
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let lab = lab_job(&env, &oid);
    let fake = council_with(Some("the fallback"), "There is no GPU here.", &[]);
    loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone()).run(&oid, &lab, LOOP);
    assert_eq!(status(&env, &oid, &lab), Status::Done);
    assert!(env.eng.state(&oid, &lab).unwrap().lease.is_none(), "the lab task has no lease any more");
    assert_eq!(order_status(&env, &oid), OrderStatus::Running);
    let asked = fake.asked.lock();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].context.contains("- the fallback: the order goes on without this lab task."));
}

#[test]
fn test_a_requested_lab_task_never_parks_the_order() {
    // The blueprint: no request goes to a person.
    let env = env_with(|s| s.max_tries = 1, |_| {});
    let oid = new_order(&env);
    let lab = lab_job(&env, &oid);
    let fake = council_with(Some("another approach"), "Try again with more budget.", &[]);   // never adds money, never lets it go
    loop_with(&env, &Arc::new(Scripted::new(&env)), fake.clone()).run(&oid, &lab, LOOP);
    assert_eq!(fake.asked.lock().len() as i64, MAX_COUNCILS_PER_RUN);
    assert_eq!(status(&env, &oid, &lab), Status::Done);
    assert_eq!(order_status(&env, &oid), OrderStatus::Running);
}

#[test]
fn test_every_number_a_test_reads_has_its_unit_rung_page_and_note() {
    // The live checker tested for a "note" and a "rung" that the schema lets a maker leave out.
    let filled = whole(&json!({"summary": "s", "numbers": [{"name": "a", "value": 1},
                                                          {"name": "b", "value": null, "unit": null, "rung": "model",
                                                           "page": "tests", "note": "n", "band": [0, 1]}]}),
                       Some("spice"), Some("orders"));
    assert_eq!(filled["numbers"], json!([
        {"name": "a", "value": 1, "unit": "", "rung": "spice", "page": "orders", "note": ""},
        {"name": "b", "value": null, "unit": "", "rung": "model", "page": "tests", "note": "n", "band": [0, 1]}]));
}

#[test]
fn test_a_makers_numbers_are_filled_in_with_the_tasks_own_rung_and_page() {
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|_| Some(answered(answer(1)))));
    let tid = claim_and_run(&env, &oid, &loop_for(&env, &agents));
    let task = env.eng.task_def(&oid, &tid).unwrap();
    let home = env.eng.home_page(&oid, &tid).unwrap().unwrap();
    let posted = env.store().latest(&oid, &home, &format!("{tid}/dryrun_ok")).unwrap().expect("the number is posted");
    assert_eq!((posted.rung, posted.page), (task.rung, home));
}

/// Runs the test, and changes the order while it runs (the order is not frozen while its result is tested).
struct ChangesWhileTesting {
    eng: Arc<Engine>,
    oid: String,
    form: Value,
    changed: AtomicBool,
}
impl RunTests for ChangesWhileTesting {
    fn run(&self, bench: &Bench, parts: &[Part], approach_dir: &Path, answer: &Value, base_dir: &Path,
           verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
        if !self.changed.swap(true, Ordering::SeqCst) {
            self.eng.change_order(&self.oid, &self.form).unwrap();
        }
        Runner.run(bench, parts, approach_dir, answer, base_dir, verify)
    }
}

#[test]
fn test_a_change_during_the_last_test_is_not_lost() {
    // The order changed while the result was being tested: it is posted, and then tested again on the new order.
    let env = env();
    let oid = new_order(&env);
    let mut form = env.store().get_order(&oid).unwrap().unwrap().form;
    form["model"] = json!("another model");
    let tester = ChangesWhileTesting { eng: env.eng.clone(), oid: oid.clone(), form, changed: AtomicBool::new(false) };
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_tester(Arc::new(tester));
    let tid = env.eng.claim(&oid, LOOP).unwrap().expect("a task is ready");
    tl.run(&oid, &tid, LOOP);
    let st = env.eng.state(&oid, &tid).unwrap();
    assert_eq!(st.result_version, 1);
    assert!(st.stale);
    assert_eq!(st.status, Status::Ready);
}

#[test]
fn test_scrub_transcript_removes_every_secret_also_inside_a_tool_name() {
    let dir = tempfile::tempdir().unwrap();
    let named = json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t2", "name": "Bash-SECRET-B", "input": {"command": "ls"}}]}});
    fs::write(dir.path().join("transcript.jsonl"), stream(&[tool_use("cat SECRET-A"), named])).unwrap();
    ok(scrub_transcript(dir.path(), &["the summary names SECRET-A".to_string()], &["SECRET-A", "SECRET-B"]));

    assert!(!dir.path().join("transcript.jsonl").exists(), "the raw log is deleted");
    let text = fs::read_to_string(dir.path().join("transcript.txt")).unwrap();
    assert!(!text.contains("SECRET-A") && !text.contains("SECRET-B"), "no secret is left: {text}");
    assert!(text.contains("tool call: Bash\n"), "{text}");
    assert!(text.contains("tool call: Bash-[redacted]\n"), "{text}");
    assert!(text.contains("the summary names [redacted]"), "{text}");
}

#[test]
fn test_a_transcript_line_of_3_mb_is_scanned_whole() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "trace-ops");
    let folder = env.dir.path().join("try-1");
    fs::create_dir_all(&folder).unwrap();
    let padding = "x".repeat(3_000_000);
    let jsonl = folder.join("transcript.jsonl");

    // the needle is at the very end of one 3 MB tool call
    fs::write(&jsonl, stream(&[tool_use(&format!("{padding} factory.sqlite"))])).unwrap();
    assert!(ok(tl.p8_hit(&job, &folder)));
    // the same line as plain text, not JSON
    fs::write(&jsonl, format!("{padding} factory.sqlite\n")).unwrap();
    assert!(ok(tl.p8_hit(&job, &folder)));
    // without the needle, nothing is found
    fs::write(&jsonl, stream(&[tool_use(&padding)])).unwrap();
    assert!(!ok(tl.p8_hit(&job, &folder)));
}

#[test]
fn test_the_transcript_names_of_the_rust_factory_are_breaches_too() {
    let env = env();
    let oid = new_order(&env);
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let job = job_for(&tl, &oid, "trace-ops");
    let folder = env.dir.path().join("try-1");
    fs::create_dir_all(&folder).unwrap();
    for needle in ["/api/memory", "target/release/factory", "factory.lock", "factory serve"] {
        fs::write(folder.join("transcript.txt"), format!("ran: {needle}\n")).unwrap();
        assert_eq!(ok(tl.p8_hit(&job, &folder)), needle != "factory serve", "{needle}");
    }
}

#[test]
fn test_a_dependency_shows_the_band_of_its_numbers_and_only_those() {
    // Through the read step: the dependency's document is what the maker reads.
    let env = env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "cost-schedule");          // survey-prior is posted: cost-schedule's dependency
    let home = env.eng.home_page(&oid, "survey-prior").unwrap().unwrap();
    let mm = || Put { unit: Some("mm"), rung: Some("model"), ..Put::by("survey-prior") };
    env.store().put_entry(&oid, &home, "survey-prior/n", &json!(3.0), mm()).unwrap();
    env.store().put_entry(&oid, &home, "survey-prior/m", &json!(4.0), mm()).unwrap();
    env.store().put_entry(&oid, &home, "survey-prior/bands", &json!({"n": [2.0, 5.0]}), Put::by("survey-prior")).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let inp = ok(tl.read(&job_for(&tl, &oid, "cost-schedule"), 1, None));
    let text = fs::read_to_string(inp.folder.join("inputs").join("survey-prior.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["numbers"]["n"]["band"], json!([2.0, 5.0]));
    assert!(doc["numbers"]["m"].get("band").is_none(), "a number with no band shows none");
    assert!(doc["numbers"].get("bands").is_none(), "the bands entry is not a number");
}

#[test]
fn test_a_task_that_reads_the_orders_page_sees_every_other_number_but_not_its_own_or_its_deps() {
    let env = env();
    let oid = new_order(&env);
    fast_forward(&env, &oid, "cost-schedule");          // survey-prior is posted: cost-schedule's dependency
    env.store().put_entry(&oid, "orders", "other/alpha", &json!(1.0), model_by("other")).unwrap();
    env.store().put_entry(&oid, "orders", "cost-schedule/beta", &json!(2.0), model_by("cost-schedule")).unwrap();
    env.store().put_entry(&oid, "orders", "survey-prior/gamma", &json!(3.0), model_by("survey-prior")).unwrap();
    env.store().put_entry(&oid, "orders", "other/summary", &json!("text"), Put::by("other")).unwrap();
    env.store().put_entry(&oid, "orders", "other/delta", &json!(4.0), Put { hidden: true, ..model_by("other") }).unwrap();
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let inp = ok(tl.read(&job_for(&tl, &oid, "cost-schedule"), 1, None));
    let text = fs::read_to_string(inp.folder.join("inputs").join("all_numbers.json")).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(all["other/alpha"], json!({"value": 1.0, "unit": null, "rung": "model"}));
    for key in ["cost-schedule/beta", "survey-prior/gamma", "other/summary", "other/delta"] {
        assert!(all.get(key).is_none(), "{key} is not a number the task sees");
    }
}

#[test]
fn test_all_numbers_is_written_only_when_there_are_other_numbers() {
    let env = env();
    let (empty, some) = (new_order(&env), new_order(&env));
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env)));
    let inp = ok(tl.read(&job_for(&tl, &empty, "cost-schedule"), 1, None));
    assert!(!inp.folder.join("inputs").join("all_numbers.json").exists());

    env.store().put_entry(&some, "orders", "other/alpha", &json!(1.0), Put { rung: Some("model"), ..Put::by("other") }).unwrap();
    let inp = ok(tl.read(&job_for(&tl, &some, "cost-schedule"), 1, None));
    let text = fs::read_to_string(inp.folder.join("inputs").join("all_numbers.json")).unwrap();
    let all: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(all, json!({"other/alpha": {"value": 1.0, "unit": null, "rung": "model"}}));
}

#[test]
fn test_post_value_error_is_a_failed_try_with_the_error_as_its_case() {
    // The engine refuses a seal-tests answer that lists no items. That is a finding, not a test case; the next try posts.
    let env = env();
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env).maker(|call| {
        if try_of(call) != 1 {
            put_file(call.workdir.join("items.json"), br#"["one", "two"]"#);
            let mut data = answer(1);
            data["seal"] = json!([{"file": "items.json"}]);
            return Some(answered(data));
        }
        Some(answered(answer(1)))             // no seal: refused
    }));
    run_task(&env, &oid, &loop_for(&env, &agents), "seal-tests");

    assert_eq!(agents.role_calls("maker").len(), 2);
    assert!(env.store().latest(&oid, "tests", "seal-tests/case/1").unwrap().is_none(),
            "a refused post is a finding, not a test case");
    let journal: Vec<String> = journal_of(&env, &oid, "seal-tests").iter()
        .map(|v| v["text"].as_str().unwrap_or_default().to_string()).collect();
    assert!(journal.iter().any(|t| t == "The answer seals no test items. List the file that holds them under \"seal\"."),
            "{journal:?}");
    assert_eq!(status(&env, &oid, "seal-tests"), Status::Done);
}

#[test]
fn test_a_bundle_that_does_not_match_its_signature_is_never_submitted() {
    let env = env_with(|_| {}, |sim| sim["fail"]["outside"] = json!(0.0));
    let oid = new_order(&env);
    fast_forward(&env, &oid, "finish-gdsii");
    let foundry = Arc::new(RejectOnce::default());
    let tl = loop_for(&env, &Arc::new(Scripted::new(&env))).with_foundry(foundry_factory(&foundry));
    let signed = || env.store().latest(&oid, "orders", "sign-tapeout/signature").unwrap().is_some();
    assert!(drive(&env, &oid, &tl, signed, 100), "the tapeout is signed");

    // a signed file changes on disk after the signature: the bundle copies the changed file
    let home = env.eng.home_page(&oid, "finish-gdsii").unwrap().unwrap();
    let artifacts = env.store().latest(&oid, &home, "finish-gdsii/artifacts").unwrap().expect("finish-gdsii posted files");
    let path = artifacts.value["files"][0]["path"].as_str().unwrap().to_string();
    fs::write(env.runs.join(&oid).join(&path), "changed after the signature").unwrap();

    let foundry_attempted = || env.store().attempts(&oid, None).unwrap().iter().any(|a| a.role == "foundry");
    assert!(drive(&env, &oid, &tl, foundry_attempted, 100));
    assert!(foundry.bundles.lock().is_empty(), "nothing is sent to the foundry");
    let attempts = env.store().attempts(&oid, None).unwrap();
    let at_foundry: Vec<_> = attempts.iter().filter(|a| a.role == "foundry").collect();
    assert_eq!(at_foundry.len(), 1);
    assert_eq!(at_foundry[0].outcome, "fail");
    assert!(at_foundry[0].summary.ends_with(" does not match the signed checksum."), "{}", at_foundry[0].summary);
}

#[test]
fn test_an_earlier_result_that_still_holds_goes_past_the_closing_council_too() {
    // the simulator keeps the earlier numbers, so the earlier result still passes its test (as in rerun_env)
    let env = env_with(|_| {}, |sim| {
        sim["staleKeep"] = json!(1.0);
        sim["fail"] = json!({});
    });
    let oid = new_order(&env);
    let agents = Arc::new(Scripted::new(&env));
    fast_forward(&env, &oid, "survey-prior");
    run_task(&env, &oid, &loop_for(&env, &agents), "survey-prior");
    fast_forward(&env, &oid, "predict-lock");
    let sits = council_with(Some("recommend tapeout"), "Try again with more budget.", &[]);
    let tl = loop_with(&env, &agents, sits.clone());
    run_task(&env, &oid, &tl, "predict-lock");
    assert_eq!(sits.asked.lock().len(), 1, "the first sitting");

    // the earlier result holds and its recommendation still stands: it is posted again, and nobody is asked
    move_number(&env, &oid, "assemble-chip", 6);
    assert_eq!(status(&env, &oid, "predict-lock"), Status::Ready);
    take(&env, &oid, "predict-lock");
    let job = job_for(&tl, &oid, "predict-lock");
    let mut inp = ok(tl.read(&job, 1, None));
    let mut tests = ok(tl.testfirst(&job, &mut inp));
    let got = ok(tl.recheck(&job, &mut inp, &mut tests));
    assert!(matches!(got, Some(Outcome::Post)));
    assert_eq!(sits.asked.lock().len(), 1, "a recommendation that still holds is not asked again");

    // a change of decision makes the council sit again; this council cannot decide, so the order is parked
    env.eng.apply_decision(&oid, "predict-lock", &json!({"question": closing_question(&env, &oid),
                                                         "choice": "change something first", "argument": "x"})).unwrap();
    let parks = loop_with(&env, &agents, council_that(None, &[]));
    move_number(&env, &oid, "assemble-chip", 7);
    take(&env, &oid, "predict-lock");
    let job = job_for(&parks, &oid, "predict-lock");
    let mut inp = ok(parks.read(&job, 1, None));
    let mut tests = ok(parks.testfirst(&job, &mut inp));
    assert!(matches!(ok(parks.recheck(&job, &mut inp, &mut tests)), Some(Outcome::Stop)), "the council parked the order");
    assert_eq!(order_status(&env, &oid), OrderStatus::Parked);

    // only a closing task has this council: survey-prior's earlier result is posted without a sitting
    claim_by_hand(&env, &oid, "survey-prior");
    let job = job_for(&tl, &oid, "survey-prior");
    let mut inp = ok(tl.read(&job, 1, None));
    let mut tests = ok(tl.testfirst(&job, &mut inp));
    assert!(matches!(ok(tl.recheck(&job, &mut inp, &mut tests)), Some(Outcome::Post)));
    assert_eq!(sits.asked.lock().len(), 1, "only a closing task has this council");
}

#[test]
fn test_a_checkers_trace_says_how_long_a_slow_step_took_and_nothing_of_what_it_did() {
    let dir = tempfile::tempdir().unwrap();
    let call = |id: &str, at: &str| json!({"type": "assistant", "timestamp": at, "message": {"content": [
        {"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "python hidden_test.py"}}]}});
    let back = |id: &str, at: &str| json!({"type": "user", "timestamp": at, "message": {"content": [
        {"type": "tool_result", "tool_use_id": id, "content": "the hidden answer"}]}});
    let events = [call("a", "2026-12-25T19:00:00.000Z"), call("b", "2026-12-25T19:00:01.000Z"),
                  back("b", "2026-12-25T19:00:03.000Z"), back("a", "2026-12-25T19:04:10.500Z")];
    fs::write(dir.path().join("transcript.jsonl"), stream(&events)).unwrap();
    ok(scrub_transcript(dir.path(), &["done".to_string()], &[]));
    let text = fs::read_to_string(dir.path().join("transcript.txt")).unwrap();
    assert_eq!(text, "tool call: Bash (250 s)\ntool call: Bash\ndone\n");
}
