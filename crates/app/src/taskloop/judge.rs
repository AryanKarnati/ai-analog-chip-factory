//! TEST, decisions, rulers, the red team, and the post.

use super::files;
use super::{
    ANSWER_FILE, Approach, Extra, FailKind, Failure, Flow, Halt, Inputs, Job, Mark, NO_VERDICT, Outcome, P8_RED_BREACH, PARKED,
    TaskLoop, Tests, short,
};
use factory_agents::prompts::{self, RedteamPrompt};
use factory_agents::testrun::{ALSO, copy_folder};
use factory_core::contracts::{
    AgentCall, AgentResult, Attempt, PARK_OPTION, RULER_OPTIONS, Step, TaskDef, TestOutcome, VERDICT_SCHEMA,
};
use factory_core::util::sha256_file;
use factory_core::{Error, py};
use factory_engine::{Engine, holds_sealed, sealed_texts};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// A council that always sits, for the task predict-lock: its card says "The council recommends tapeout, or names what has to
/// change first." The first option is the recommendation; the second names what has to change first.
pub(crate) const CLOSING_TASK: &str = "predict-lock";
/// The closing council's options: the recommendation, then what has to change first.
const CLOSING_OPTIONS: [&str; 2] = ["recommend tapeout", "change something first"];
/// The councils that reopened tasks, per order; from the fourth the reopen list is empty.
const CLOSING_MAX_REOPENS: usize = 3;
/// The winner's numbers in the closing council's context, at most this many.
const CLOSING_NUMBERS: usize = 40;
/// Four cards test against a number that only the council can set: the words of the card name it.
static COUNCIL_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"the council's (margin|bar)").expect("a valid pattern"));
const MARGINS: &[&str] = &["5%", "10%", "20%", "30%", "50%", "100%"];
const BARS: &[&str] = &["90% of the seeds", "95% of the seeds", "99% of the seeds"];
/// The council's choice that lets a changed ruler in (RULER_OPTIONS holds it second).
pub(crate) const ACCEPT: &str = RULER_OPTIONS[1];
const HIDDEN_PART: &str = "hidden";
const RED_TEAM_TRIES: usize = 2;
/// The answer of a maker that has nothing in it (assets/made.py, EMPTY_ANSWER).
static EMPTY_ANSWER: LazyLock<Value> = LazyLock::new(|| {
    json!({"summary": "", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [],
           "seal": [], "decision_needed": null})
});

impl TaskLoop {
    /// Tests each approach (after the ruler changes and any decision it asked for), then posts the first pass or fails the
    /// try. A decision gives a new test: every approach is tested again against it. A waiting approach is made when its turn
    /// comes and none has passed.
    pub(crate) fn judge(&self, job: &Job, inp: &mut Inputs, tests: Tests, approaches: &mut [Approach]) -> Flow<Outcome> {
        job.run.beat(Some(Step::Test), Some(0.85))?;
        let mut tests = tests;
        let mut i = 0;
        while i < approaches.len() {
            if approaches[i].mark == Mark::Waiting {
                if approaches[..i].iter().any(|ap| ap.mark == Mark::Pass) {
                    break;
                }
                let left = approaches.len() - i;
                if !self.make_next(job, inp, &tests, &mut approaches[i], left)? {
                    break;
                }
                if self.engine.restart_requested(job.oid(), job.tid())? {
                    return self.start_over(job, approaches);
                }
                job.run.beat(Some(Step::Test), Some(0.85))?;
            }
            if approaches[i].case.is_none() {
                self.ruler_changes(job, inp, &mut approaches[i])?;
            }
            if approaches[i].case.is_none() && !approaches[i].decided && question(&approaches[i]).is_some() {
                let Some(new_tests) = self.decide_first(job, inp, &mut approaches[i])? else {
                    self.finish_attempts(approaches, false)?;
                    return Ok(Outcome::Stop);
                };
                tests = new_tests;
                test_again(approaches);
                i = 0;
                continue;
            }
            if approaches[i].case.is_none() && approaches[i].mark == Mark::Running {
                self.test_one(job, inp, &tests, &mut approaches[i])?;
                if let Some(fault) = approaches[i].fault.clone() {
                    tests = self.repair(job, inp, &tests, &fault)?;
                    approaches[i].fault = None;
                    test_again(approaches);
                    i = 0;
                    continue;
                }
            }
            i += 1;
        }
        if let Some(winner) = approaches.iter().position(|ap| ap.mark == Mark::Pass) {
            if job.tid() == CLOSING_TASK && !self.closed_by_council(job, &approaches[winner], false)? {
                self.finish_attempts(approaches, false)?;
                return Ok(Outcome::Stop);
            }
            return self.post(job, inp, approaches, winner, false);
        }
        let failing = approaches.iter().filter(|ap| !matches!(ap.mark, Mark::Pass | Mark::Waiting))
            .min_by_key(|ap| fail_kind(ap));
        let Some(failing) = failing else {
            return Err(Halt::Err(Error::other("no approach was made")));
        };
        let report = if failing.answer.is_some() { failing.summary.clone() } else { String::new() };
        let fail = Failure { n: inp.n, case: failing.case.clone().unwrap_or_default(), attempt_id: failing.attempt_id,
                             kind: fail_kind(failing), report };
        self.finish_attempts(approaches, false)?;
        Ok(Outcome::Fail(fail))
    }

    /// Before the first test is written, the council sets the margin or the bar that the card's test uses, once per task: the
    /// checker writes that number into the test, and the maker reads it (round 7). False when the order was parked and the run
    /// stops.
    pub(crate) fn measure_council(&self, job: &Job, inp: &mut Inputs) -> Flow<bool> {
        let Some((asked, options)) = measure_question(&job.task) else {
            return Ok(true);
        };
        if inp.decisions.iter().any(|d| d["question"].as_str() == Some(asked.as_str())) {
            return Ok(true);
        }
        let note = "The checker writes this number into the test, and the maker reads it.";
        let decision = self.ask_council(job, &asked, &options, Extra { note, ..Extra::default() })?;
        if decision["choice"].is_null() {
            self.undecided(job, &decision)?;
            return Ok(false);
        }
        self.engine.apply_decision(job.oid(), job.tid(), &decision)?;
        inp.decisions = self.engine.decisions(job.oid(), job.tid())?;
        Ok(true)
    }

    /// The council that always sits for a closing task (CLOSING, round 7). It decides after the test has passed and before the
    /// post. True when the result may be posted, False when the order was parked and the run stops.
    ///
    /// A result posted again on a rerun keeps its decision when that was the first option; after the second option the council
    /// sits again. From the fourth council that reopened tasks on, the reopen list is emptied (CLOSING_MAX_REOPENS).
    pub(crate) fn closed_by_council(&self, job: &Job, winner: &Approach, held: bool) -> Flow<bool> {
        let (recommend, change) = (CLOSING_OPTIONS[0], CLOSING_OPTIONS[1]);
        let question = format!("The result passed its test. The blueprint says: {} What do you recommend?",
                               job.task.council.as_deref().unwrap_or(""));
        let decided: Vec<Value> = self.engine.decisions(job.oid(), job.tid())?.into_iter()
            .filter(|d| d["question"].as_str() == Some(question.as_str())).collect();
        if held && decided.last().is_some_and(|d| d["choice"] == recommend) {
            return Ok(true);
        }
        let answer = winner.answer.clone().unwrap_or_default();
        let mut lines: Vec<String> = answer["numbers"].as_array().into_iter().flatten().filter(|n| n.is_object())
            .take(CLOSING_NUMBERS).map(number_line).collect();
        lines.push("To change something first, vote for that and list the tasks to reopen.".into());
        let note = lines.join("\n");
        let options = [recommend.to_string(), change.to_string()];
        let mut decision = self.ask_council(job, &question, &options, Extra { report: &winner.summary, note: &note,
                                                                           ..Extra::default() })?;
        if decision["choice"].is_null() {
            self.undecided(job, &decision)?;
            return Ok(false);
        }
        let reopened = self.engine.store.council(job.oid(), Some(job.tid()))?.iter()
            .filter(|c| c["question"].as_str() == Some(question.as_str()) && c["choice"] == change && py::truthy(&c["reopen"]))
            .count();
        if reopened >= CLOSING_MAX_REOPENS {
            decision["reopen"] = json!([]);
        }
        if decision["choice"] == change && py::truthy(&decision["reopen"]) {
            self.engine.sit_again(job.oid(), job.tid())?;
        }
        self.engine.apply_decision(job.oid(), job.tid(), &decision)?;
        Ok(true)
    }

    /// A maker asked for a decision: the council decides, the checker writes the test again, and the approach is made again with
    /// every decision. Returns the new test, or None when the order is parked (§5.5 B).
    fn decide_first(&self, job: &Job, inp: &mut Inputs, ap: &mut Approach) -> Flow<Option<Tests>> {
        let Some((asked, options)) = question(ap) else {
            return Ok(None);
        };
        ap.decided = true;
        let decision = self.ask_council(job, &asked, &options, Extra { report: &ap.summary, note: &asked, ..Extra::default() })?;
        if decision["choice"].is_null() {
            self.undecided(job, &decision)?;
            return Ok(None);
        }
        // the council may stop the order (round 6)
        if py::str_of(&decision["choice"]).to_lowercase().starts_with(PARK_OPTION) {
            let mut parked_choice = decision.clone();
            parked_choice["choice"] = json!(PARK_OPTION);
            self.engine.apply_council(job.oid(), job.tid(), &parked_choice)?;
            self.let_go(job, PARKED);
            return Ok(None);
        }
        self.engine.apply_decision(job.oid(), job.tid(), &decision)?;
        self.engine.pay_for_decision(job.oid(), job.tid(), ap.cost)?;
        inp.decisions = self.engine.decisions(job.oid(), job.tid())?;
        let new_tests = self.testfirst(job, inp)?;
        if let Some(id) = ap.attempt_id.take() {
            self.engine.store.finish_attempt(id, "fail", ap.cost, "Asked the council; the maker ran again with its decision.")?;
        }
        self.prepare(job, ap, inp, &new_tests)?;
        let budget = self.budget(job)?;
        self.make_one(job, inp, ap, &new_tests, budget)?;
        Ok(Some(new_tests))
    }

    /// A maker that lists a ready ruler it does not build asks for a change: the council decides before the test, and the item
    /// leaves the answer either way (§5.5 A).
    pub(crate) fn ruler_changes(&self, job: &Job, inp: &mut Inputs, ap: &mut Approach) -> Flow<()> {
        let Some(mut answer) = ap.answer.clone() else {
            return Ok(());
        };
        let mut kept = Vec::new();
        for item in answer["tools"].as_array().cloned().unwrap_or_default() {
            let name = item["name"].as_str().unwrap_or("");
            let rec = if name.is_empty() { None } else { inp.tools_index.get(name).cloned() };
            let ready = rec.is_some_and(|r| r["status"] == "ready");
            if ready && self.tools.is_ruler(name) && !self.tools.may_change(&job.task, name) {
                self.ruler_change(job, inp, ap, name, &item)?;
            } else {
                kept.push(item);
            }
        }
        answer["tools"] = Value::Array(kept);
        ap.answer = Some(answer);
        Ok(())
    }

    /// One listed ruler that the maker wants changed: the council decides, and the change is used only when it accepts.
    fn ruler_change(&self, job: &Job, inp: &mut Inputs, ap: &Approach, name: &str, item: &Value) -> Flow<()> {
        let rec = inp.tools_index.get(name).cloned().unwrap_or_default();
        let outputs = ap.folder.join("outputs").canonicalize().ok();
        let file = item["file"].as_str().unwrap_or("");
        let source = files::inside(&ap.folder, file)
            .filter(|found| outputs.as_ref().is_some_and(|out| found.starts_with(out)));
        let Some(source) = source else {
            let text = format!("{} listed the ruler {name} with no file under outputs. It was not changed.", job.tid());
            return journal_finding(&self.engine, job, &text);
        };
        let key = (name.to_string(), sha256_file(&source)?);
        if !job.asked.lock().insert(key) {
            return Ok(());
        }
        let described = rec["description"].as_str().filter(|d| !d.is_empty()).map(str::to_string)
            .unwrap_or_else(|| self.tools.description(name));
        let said = item["description"].as_str().filter(|d| !d.is_empty()).unwrap_or("it gave no reason");
        let change = short(said, 600);
        let mut posted = Vec::new();
        for t in self.engine.task_defs(job.oid())?.values() {
            if t.tools.iter().any(|tool| tool == name) && self.engine.state(job.oid(), &t.id)?.result_version > 0 {
                posted.push(t.id.clone());
            }
        }
        let posted = if posted.is_empty() { "none".to_string() } else { posted.join(", ") };
        let old = rec["path"].as_str().filter(|p| !p.is_empty()).map(PathBuf::from);
        let note = format!("The current {name}:\n{}\n\nThe new file ({}):\n{}\n\nTasks that list {name} and have posted: \
                            {posted}.", files::head_of(old.as_deref()), job.tid(), files::head_of(Some(&source)));
        let question = format!("{} wants to change the ruler {name}: {change}", job.tid());
        let options: Vec<String> = RULER_OPTIONS.iter().map(|o| o.to_string()).collect();
        let extra = Extra { report: &ap.summary, note: &note, ..Extra::default() };
        let decision = self.ask_council(job, &question, &options, extra)?;
        if decision["choice"] != ACCEPT {
            let text = format!("The council kept the ruler {name}. The change was not used.");
            return journal_finding(&self.engine, job, &text);
        }
        if !self.engine.change_ruler(job.oid(), job.tid(), name, &source, &described, &decision)? {
            let text = format!("The ruler {name} did not change: the engine refused the file.");
            return journal_finding(&self.engine, job, &text);
        }
        let mut last = None;
        for folder in std::iter::once(inp.folder.clone()).chain(approach_folders(&inp.folder)) {
            last = Some(self.tools.materialize(job.oid(), &self.engine.store, &folder.join("tools"), &job.task.tools)?);
        }
        if let Some(mat) = last {
            inp.tools_index = mat.index;
            inp.expected = mat.expected;
        }
        let text = format!("The council accepted the change to the ruler {name}.");
        journal_finding(&self.engine, job, &text)
    }

    /// Runs the open and hidden parts on one approach, then the red team if the oracle is judgment.
    pub(crate) fn test_one(&self, job: &Job, inp: &Inputs, tests: &Tests, ap: &mut Approach) -> Flow<()> {
        let answer = ap.answer.clone().unwrap_or_default();
        let rules = |dir: &Path| self.tools.verify_rulers(dir, &inp.expected);
        let verify: Option<&dyn Fn(&Path) -> Vec<String>> = if ap.earlier { None } else { Some(&rules) };
        let bench = job.bench(&inp.sealed, job.settings.test_timeout_s);
        let outcome = self.tester.run(&bench, &tests.parts(), &ap.folder, &answer, &inp.folder, verify);
        job.run.beat(None, None)?;        // a test that was cancelled while it waited for memory says nothing about the result
        if let Some(text) = self.breached(job, &ap.folder)? {
            return self.breach(job, ap, text);
        }
        if let Some(fault) = outcome.fault.clone() {       // not the maker's fault: no case, no try lost (§5.5 Y)
            ap.fault = Some(fault);
            return Ok(());
        }
        if !outcome.passed {
            let case = self.case(job, &outcome)?;
            ap.fail(case, Mark::Fail);
            return Ok(());
        }
        if job.task.oracle.iter().any(|o| o == "judgment") {
            self.red_team(job, inp, ap)?;
            if ap.case.is_some() {
                return Ok(());
            }
        }
        ap.mark = Mark::Pass;
        Ok(())
    }

    /// The case a failed test gives the next try. A hidden case that holds a sealed item becomes a fixed sentence, because cases
    /// are stored, journaled and read by makers (§5.5 H, Y).
    pub(crate) fn case(&self, job: &Job, outcome: &TestOutcome) -> Flow<String> {
        let case = outcome.case.clone().filter(|c| !c.is_empty()).unwrap_or_else(|| "The test failed.".into());
        let broke = |d: &&Value| !py::truthy(&d["passed"]) && d["part"].as_str() == Some(HIDDEN_PART);
        let Some(first) = outcome.details.iter().find(broke) else {
            return Ok(case);
        };
        let mut texts: Vec<String> = Vec::new();
        for entry in self.engine.sealed_items(job.oid())? {
            for item in entry["items"].as_array().into_iter().flatten() {
                texts.extend(sealed_texts(item));
            }
        }
        // several files can break at once: only the text that holds a sealed item is replaced
        let safe = case.split(ALSO).map(|text| {
            if holds_sealed(text.as_bytes(), &texts) { format!("Hidden test: {} failed.", py::str_of(&first["name"])) }
            else { text.to_string() }
        });
        Ok(safe.collect::<Vec<_>>().join(ALSO))
    }

    /// A checker from the red team tries to break the claim. Its 'pass' false fails the approach. A call without a verdict (an
    /// error, no answer, or a breach of its own folder) is made once more; the second one fails the approach (§5.5, round 6).
    fn red_team(&self, job: &Job, inp: &Inputs, ap: &mut Approach) -> Flow<()> {
        let mut verdict = None;
        for _ in 0..RED_TEAM_TRIES {
            verdict = self.red_team_once(job, inp, ap)?;
            if verdict.is_some() {
                break;
            }
        }
        match verdict {
            None => ap.fail(NO_VERDICT, Mark::Error),
            Some(verdict) if verdict["pass"] == false => ap.fail(verdict_case(&verdict), Mark::Fail),
            Some(_) => {}
        }
        Ok(())
    }

    /// One red team call in its own folder under the order's redteam/ folder. Returns its verdict, or None when it gave none (its
    /// attempt is closed as error, or as void for a breach, which is journaled as a finding). Only the red team's folder is
    /// scanned: the maker's folder was scanned after the maker's own call.
    fn red_team_once(&self, job: &Job, inp: &Inputs, ap: &Approach) -> Flow<Option<Value>> {
        let (oid, tid) = (job.oid(), job.tid());
        let workdir = self.runs_dir.join(oid).join("redteam").join(tid).join(format!("{}-{}", inp.n, ap.index));
        files::reset(&workdir)?;
        if ap.folder.join("outputs").is_dir() {
            copy_folder(&ap.folder.join("outputs"), &workdir.join("outputs"))?;
        }
        copy_folder(&inp.folder.join("inputs"), &workdir.join("inputs"))?;
        let answer = ap.answer.clone().unwrap_or_default();
        files::dump(&workdir.join("result.json"), &answer)?;
        let prompt = prompts::redteam_prompt(&RedteamPrompt {
            task: &job.task, order: &job.order, answer: &answer, decisions: &inp.decisions, machine: Some(&job.machine),
            web: job.web, blueprint_raw: Some(&self.blueprint().raw), cases: &inp.cases,
        });
        let mut call = AgentCall::new("redteam", oid, tid, prompt, &workdir);
        call.schema = Some((*VERDICT_SCHEMA).clone());
        call.timeout_s = job.settings.agent_timeout_s;
        call.max_budget_usd = Some(self.check_budget(job)?);
        call.cancel = Some(job.run.cancel.clone());
        call.meta = json!({"try": inp.n, "approach": ap.index, "kind": job.task.kind, "rung": job.task.rung})
            .as_object().cloned().unwrap_or_default();
        call.deny_paths = self.redteam_deny(job)?;
        call.read_paths = job.needs.clone().unwrap_or_default();
        call.web = job.web;
        let attempt = Attempt::new(oid, tid, inp.n, ap.index as i64, "redteam", workdir.display().to_string());
        let attempt = self.engine.store.start_attempt(&attempt)?;
        let waits = self.only_waits(job);
        let result = job.checker.run(&call, Some(&waits));
        self.book(job, &result)?;
        job.run.beat(None, None)?;
        let cost = result.cost_usd;
        if result.unavailable {
            let said = result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or(super::UNAVAILABLE_REASON);
            let reason = short(said, 300);
            self.engine.store.finish_attempt(attempt, "expired", cost, &reason)?;
            return Err(Halt::Err(Error::Unavailable { reason, retry_at: result.retry_at, cost_usd: 0.0 }));
        }
        if self.p8_hit(job, &workdir)? {
            self.engine.store.finish_attempt(attempt, "void", cost, P8_RED_BREACH)?;
            journal_finding(&self.engine, job, P8_RED_BREACH)?;
            return Ok(None);
        }
        let Some(verdict) = verdict_of(&result) else {
            self.engine.store.finish_attempt(attempt, "error", cost, NO_VERDICT)?;
            return Ok(None);
        };
        if verdict["pass"] == true {
            self.engine.store.finish_attempt(attempt, "pass", cost, "The red team could not break the claim.")?;
        } else {
            self.engine.store.finish_attempt(attempt, "fail", cost, &short(&verdict_case(&verdict), 500))?;
        }
        Ok(Some(verdict))
    }

    /// Posts the winner. held: it is the earlier result, posted again as it is.
    pub(crate) fn post(&self, job: &Job, inp: &Inputs, approaches: &mut [Approach], winner: usize, held: bool) -> Flow<Outcome> {
        job.run.beat(Some(Step::Post), Some(1.0))?;
        let mut answer = approaches[winner].answer.clone().unwrap_or_default();
        if held {         // handled when it was posted first, so nothing is asked again (§5.5 U)
            if let Some(given) = answer.as_object_mut() {
                for key in ["requests", "library", "tools", "journal"] {
                    given.insert(key.into(), json!([]));
                }
                given.insert("decision_needed".into(), Value::Null);
            }
        } else {
            files::dump(&approaches[winner].folder.join(ANSWER_FILE), &answer)?;
        }
        let folder = approaches[winner].folder.clone();
        let attempt_id = approaches[winner].attempt_id;
        let posted = self.engine.post(job.oid(), job.tid(), job.loop_id(), attempt_id, &answer, &inp.info.versions,
                                      Some(&folder), held);
        match posted {
            Ok(()) => {
                self.finish_attempts(approaches, false)?;
                Ok(Outcome::Post)
            }
            Err(Error::Invalid(text)) => {
                let said = text.trim();
                let said = if said.is_empty() { "The post was refused." } else { said };
                approaches[winner].fail(said, Mark::Error);
                let case = approaches[winner].case.clone().unwrap_or_default();
                let kind = fail_kind(&approaches[winner]);
                self.finish_attempts(approaches, false)?;
                Ok(Outcome::Fail(Failure { n: inp.n, case, attempt_id, kind, report: String::new() }))
            }
            Err(other) => Err(Halt::from(other)),
        }
    }
}

/// The verdict of a red team call: its data when the call worked and says true or false. A red team that could not check the
/// claim says null: that is no verdict, and it must not count against the work (PILOT-LOG.md, F2).
fn verdict_of(result: &AgentResult) -> Option<Value> {
    result.data.clone().filter(|d| result.ok && d["pass"].is_boolean())
}

/// The case of a red team that broke the claim: its own words, or the fixed sentence when it gave none.
fn verdict_case(verdict: &Value) -> String {
    let said = if py::truthy(&verdict["case"]) { py::str_of(&verdict["case"]) } else { String::new() };
    let said = said.trim();
    if said.is_empty() { "The red team broke the claim.".into() } else { said.into() }
}

/// One number of the closing council's context: "- name = value unit".
fn number_line(n: &Value) -> String {
    let unit = if py::truthy(&n["unit"]) { format!(" {}", py::str_of(&n["unit"])) } else { String::new() };
    format!("- {} = {}{unit}", py::str_of(&n["name"]), py::str_of(&n["value"]))
}

/// A journal entry of kind "finding", the Python default.
fn journal_finding(engine: &Engine, job: &Job, text: &str) -> Flow<()> {
    engine.journal(job.oid(), job.tid(), text, "finding")?;
    Ok(())
}

/// The approach folders of a try, sorted (Python's glob `approach-*`).
fn approach_folders(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("approach-"))).collect();
    found.sort();
    found
}

/// Every approach that was tested, or that a decision or a repair changed, is tested again.
fn test_again(approaches: &mut [Approach]) {
    for ap in approaches {
        ap.test_again();
    }
}

/// The maker's decision question and its options, or None when the maker asked for none.
fn question(ap: &Approach) -> Option<(String, Vec<String>)> {
    let q = ap.answer.as_ref()?.get("decision_needed")?;
    if !q.is_object() {
        return None;
    }
    let options: Vec<String> = q["options"].as_array().into_iter().flatten().map(py::str_of)
        .filter(|o| !o.trim().is_empty()).collect();
    if options.is_empty() {
        return None;
    }
    let asked = if py::truthy(&q["question"]) { py::str_of(&q["question"]) } else { "What should be done?".into() };
    Some((asked, options))
}

/// The question for the council's margin or bar, when the card's test names one; None otherwise (round 7).
fn measure_question(task: &TaskDef) -> Option<(String, Vec<String>)> {
    let test = task.test.as_deref().unwrap_or("");
    let found = COUNCIL_NUMBER.captures(test)?;
    let phrase = found.get(0)?.as_str();
    let word = found.get(1)?.as_str();
    let sentence = test.split(". ").find(|s| s.contains(phrase)).unwrap_or(test);
    let question = format!("The blueprint's test for this task says: \"{sentence}\" How large is the council's {word}?");
    let pool: &[&str] = if word == "margin" { MARGINS } else { BARS };
    Some((question, pool.iter().map(|o| o.to_string()).collect()))
}

/// What engine.fail_try gets for a failed approach. A breach is void (it was journaled when found). A maker that stopped, an
/// answer that does not fit, a refused post and a red team with no verdict are findings: journaled, but no test comes from them.
/// Only a case a test found is a case (§5.4, round 6).
fn fail_kind(ap: &Approach) -> FailKind {
    match ap.mark {
        Mark::Void => FailKind::Void,
        Mark::Error => FailKind::Finding,
        _ => FailKind::Case,
    }
}

/// The answer with every part present, so every test reads the same shape: a part left out or set to null is taken from the
/// empty answer, and a number gets an empty unit and note, and the task's rung and page (round 6 and 8).
pub(crate) fn whole(answer: &Value, rung: Option<&str>, page: Option<&str>) -> Value {
    let mut whole = EMPTY_ANSWER.clone();
    if let (Some(out), Some(given)) = (whole.as_object_mut(), answer.as_object()) {
        for (key, value) in given {
            if !value.is_null() {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    let usual = json!({"unit": "", "rung": rung, "page": page, "note": ""});
    if let Some(numbers) = whole.get_mut("numbers").and_then(Value::as_array_mut) {
        for n in numbers.iter_mut() {
            let Some(given) = n.as_object() else {
                continue;
            };
            let mut merged: Map<String, Value> = usual.as_object().cloned().unwrap_or_default();
            for (key, value) in given {
                if !value.is_null() || key == "value" {
                    merged.insert(key.clone(), value.clone());
                }
            }
            *n = Value::Object(merged);
        }
    }
    whole
}
