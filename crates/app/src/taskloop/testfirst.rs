//! TESTFIRST: the test is written before anything is made, checked, and repaired once when it breaks; and the earlier
//! result is tested again before a rerun makes a new one (DESIGN §5.0, §5.5 A, I, U, W, Y).

use super::files::{self, inside, write_files};
use super::fence::scrub_transcript;
use super::judge::CLOSING_TASK;
use super::read::reusable;
use super::{ANSWER_FILE, CHECKER_CASE, Approach, FailKind, Flow, Halt, Inputs, Job, Mark, Outcome, TaskLoop, Tests, short};
use factory_agents::prompts::{self, CheckerPrompt};
use factory_agents::testrun::{self, Files};
use factory_core::contracts::{AgentCall, CANARY, Attempt, Step, TESTWRITER_SCHEMA};
use factory_core::store::Put;
use factory_core::util::{sha256_file, token_hex};
use factory_core::{Error, py};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

/// The checker gets this many calls for its test (§5.0).
const CHECKER_TRIES: usize = 2;
/// A checker's ruler gets this many seconds for its self-test (§5.5 A).
const RULER_SELFTEST_S: f64 = 120.0;
/// The text of a refused ruler: it now exists, so the checker uses it (§5.5 A).
const LANDED: &str = "now exists. Use tools/";

/// A tool's name as the blueprint writes it. A checker also gives its file's name: "check_em" or "check_em.py".
fn tool_name(given: &str) -> String {
    given.trim().trim_end_matches(".py").replace('_', "-")
}
/// The checker's test runs get this many seconds each.
const CHECK_S: f64 = 60.0;

/// What the checker wrote about its test, and the canary it was given.
#[derive(Debug, Clone)]
struct Meta {
    open_description: String,
    hidden_description: String,
    canary: String,
}

/// A checker's test folder: the hidden and sealed parts go when it goes out of scope, also when the call panics.
struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for folder in &self.0 {
            let _ = fs::remove_dir_all(folder);     // the hidden parts live in the database only (§5.5 P)
        }
    }
}

fn finding() -> Halt {
    Halt::TryFailed { case: CHECKER_CASE.into(), kind: FailKind::Finding }
}

fn open_key(tid: &str) -> String {
    format!("{tid}/open")
}
fn hidden_key(tid: &str) -> String {
    format!("{tid}/hidden")
}

/// A field of the checker's answer as text, the way Python's `str(x or "")` reads it.
fn text_of(data: &Value, key: &str) -> String {
    let value = &data[key];
    if py::truthy(value) { py::str_of(value) } else { String::new() }
}

/// The files of a stored test: name -> text.
fn files_of(value: &Value) -> Files {
    value.as_object().into_iter().flatten().filter_map(|(name, text)| Some((name.clone(), text.as_str()?.to_string()))).collect()
}

impl TaskLoop {
    /// Reuses the stored test if it still matches the inputs, cases and decisions; otherwise the checker writes it.
    pub(crate) fn testfirst(&self, job: &Job, inp: &mut Inputs) -> Flow<Tests> {
        job.run.beat(Some(Step::Testfirst), Some(0.1))?;
        let oid = job.oid();
        let open_e = self.engine.store.latest_with_hidden(oid, "tests", &open_key(job.tid()))?;
        let hid_e = self.engine.store.latest_with_hidden(oid, "tests", &hidden_key(job.tid()))?;
        let mut stored = None;
        let mut canary = None;
        if let (Some(open_e), Some(hid_e)) = (&open_e, &hid_e) {
            let tests = Tests { open: files_of(&open_e.value["files"]), hidden: files_of(&hid_e.value["files"]),
                                description: text_of(&open_e.value, "description") };
            canary = hid_e.value["canary"].as_str().map(String::from);
            if reusable(open_e, inp) {
                return Ok(tests);
            }
            stored = Some(tests);
        }
        let tests = self.write_tests(job, inp, stored, canary, Vec::new())?;
        job.run.beat(None, Some(0.2))?;
        Ok(tests)
    }

    /// Calls the checker until the test has no problems, then stores it. A test with problems goes back to the checker.
    /// A checker that writes no runnable test in time is a finding, not a case: Halt::TryFailed with FailKind::Finding.
    fn write_tests(&self, job: &Job, inp: &mut Inputs, earlier: Option<Tests>, canary: Option<String>,
                   problems: Vec<String>) -> Flow<Tests> {
        let folder_name = inp.folder.file_name().unwrap_or(inp.folder.as_os_str());
        let workdir = self.runs_dir.join(job.oid()).join("checker").join(job.tid()).join(folder_name);
        let canary = canary.filter(|c| !c.is_empty()).unwrap_or_else(|| format!("{CANARY}{}", token_hex(16)));
        let (mut problems, mut earlier) = (problems, earlier);
        let (mut calls_left, mut extra_used, mut made) = (CHECKER_TRIES, false, 0);
        while made < calls_left {
            made += 1;
            let (tests, meta, next, only_landed) = self.checker_once(job, inp, &workdir, &problems, earlier.as_ref(), &canary)?;
            scrub_transcript(&workdir, &summary_lines(&meta), &[canary.as_str()])?;
            problems = next;
            if problems.is_empty() {
                self.store_tests(job, inp, &tests, &meta)?;
                return Ok(tests);
            }
            if !tests.open.is_empty() || !tests.hidden.is_empty() {
                earlier = Some(tests);
            }
            if only_landed && !extra_used {
                extra_used = true;
                calls_left += 1;
            }
        }
        Err(finding())
    }

    /// The checker repairs a test that broke a rule or ended without a verdict (§5.5 Y). The maker is not blamed.
    /// Once per try: a second fault is a finding, as a checker that writes no runnable test is.
    pub(crate) fn repair(&self, job: &Job, inp: &mut Inputs, tests: &Tests, fault: &str) -> Flow<Tests> {
        if inp.repairs > 0 {
            return Err(finding());
        }
        inp.repairs += 1;
        job.run.beat(Some(Step::Testfirst), Some(0.1))?;
        let Some(hid) = self.engine.store.latest_with_hidden(job.oid(), "tests", &hidden_key(job.tid()))? else {
            return Err(Halt::Err(Error::not_found(format!("the hidden test of {}", job.tid()))));
        };
        let canary = hid.value["canary"].as_str().map(String::from);
        self.write_tests(job, inp, Some(tests.clone()), canary, vec![fault.to_string()])
    }

    /// Stores the open part (with its description and what it covers) and the hidden part, which no maker may read.
    fn store_tests(&self, job: &Job, inp: &Inputs, tests: &Tests, meta: &Meta) -> Flow<()> {
        let open = json!({"description": meta.open_description, "files": tests.open, "versions": inp.info.versions,
                          "cases_covered": inp.cases.len(), "decisions_covered": inp.decisions.len()});
        self.engine.store.put_entry(job.oid(), "tests", &open_key(job.tid()), &open, Put::by(job.tid()))?;
        let hidden = json!({"description": meta.hidden_description, "files": tests.hidden, "canary": meta.canary});
        self.engine.store.put_entry(job.oid(), "tests", &hidden_key(job.tid()), &hidden,
                                    Put { hidden: true, ..Put::by(job.tid()) })?;
        Ok(())
    }

    /// One checker call in its own folder, which starts with its earlier test. Returns (the test files it left, meta,
    /// problems, only_landed); the test counts only when there are no problems. The hidden and sealed folders are deleted
    /// here, whatever the outcome. only_landed is True when the only problem is a ruler that another checker registered first.
    fn checker_once(&self, job: &Job, inp: &mut Inputs, workdir: &Path, problems_in: &[String], earlier: Option<&Tests>,
                    canary: &str) -> Flow<(Tests, Meta, Vec<String>, bool)> {
        files::reset(workdir)?;
        for sub in ["inputs", "tools"] {
            testrun::copy_folder(&inp.folder.join(sub), &workdir.join(sub))?;
        }
        if !inp.sealed.is_empty() {
            write_files(&workdir.join("sealed"), &inp.sealed, false)?;
        }
        if let Some(earlier) = earlier {
            write_files(&workdir.join("tests").join("open"), &earlier.open, false)?;
            write_files(&workdir.join("tests").join("hidden"), &earlier.hidden, false)?;
        }
        for part in ["open", "hidden"] {                    // so the checker can run the tests it writes (§5.5 Y)
            let folder = workdir.join("tests").join(part);
            fs::create_dir_all(&folder)?;
            testrun::put_made(&folder)?;
        }
        let mut sealed_names: Vec<String> = inp.sealed.keys().cloned().collect();
        sealed_names.sort();
        let budget = self.check_budget(job)?;
        let prompt = prompts::checker_prompt(&CheckerPrompt {
            task: &job.task, order: &job.order, info: &inp.info, cases: &inp.cases, canary, tools_index: Some(&inp.tools_index),
            decisions: &inp.decisions, problems: problems_in, earlier: earlier.is_some(), rerun: inp.rerun.as_ref(),
            machine: Some(&job.machine), web: job.web, sealed: &sealed_names, minutes: Some(job.settings.agent_timeout_s / 60.0),
            test_minutes: Some(job.settings.test_timeout_s / 60.0),
            budget_usd: Some(budget), blueprint_raw: Some(&self.blueprint().raw),
        });
        let mut call = AgentCall::new("checker", job.oid(), job.tid(), prompt, workdir);
        call.schema = Some(TESTWRITER_SCHEMA.clone());
        call.max_budget_usd = Some(budget);
        call.timeout_s = job.settings.agent_timeout_s;
        call.cancel = Some(job.run.cancel.clone());
        call.web = job.web;
        call.meta = json!({"try": inp.n, "canary": canary, "kind": job.task.kind, "rung": job.task.rung,
                           "missing_rulers": self.missing(job, inp, true), "problems": problems_in.len(), "run": inp.runs()})
            .as_object().cloned().unwrap_or_default();
        call.deny_paths = self.checker_deny(job, workdir)?;
        call.read_paths = job.needs.clone().unwrap_or_default();
        let attempt = self.engine.store.start_attempt(&Attempt::new(job.oid(), job.tid(), inp.n, 0, "checker",
                                                                    workdir.to_string_lossy().into_owned()))?;
        let waits = self.only_waits(job);
        let (result, mut open, hidden) = {
            let _cleanup = Cleanup(vec![workdir.join("tests").join("hidden"), workdir.join("sealed")]);
            let result = job.checker.run(&call, Some(&waits));
            let open = files::test_files(&workdir.join("tests").join("open"));
            let hidden = files::test_files(&workdir.join("tests").join("hidden"));
            (result, open, hidden)
        };
        self.book(job, &result)?;
        if result.unavailable {
            let reason = short(result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or(super::UNAVAILABLE_REASON), 300);
            self.engine.store.finish_attempt(attempt, "expired", result.cost_usd, &reason)?;
            scrub_transcript(workdir, &[], &[canary])?;
            return Err(Halt::Err(Error::Unavailable { reason, retry_at: result.retry_at, cost_usd: 0.0 }));
        }
        let data = result.data.clone().filter(Value::is_object).unwrap_or_else(|| json!({}));
        let meta = Meta { open_description: text_of(&data, "open_description"),
                          hidden_description: text_of(&data, "hidden_description"), canary: canary.to_string() };
        let (mut problems, mut only_landed) = self.rulers(job, inp, workdir, &data, &mut open)?;
        let tests = Tests { open, hidden, description: meta.open_description.clone() };
        if !result.ok {                  // its folder may still hold the earlier test, which it did not go through
            let why = short(result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or("there was no answer"), 300);
            problems.push(format!("You stopped before the end: {why}"));
            only_landed = false;
        } else if tests.open.is_empty() || tests.hidden.is_empty() {
            problems.push(if tests.open.is_empty() { "The checker did not write an open test." }
                          else { "The checker did not write a hidden test." }.into());
            only_landed = false;
        } else if problems.is_empty() {
            problems = self.test_problems(job, inp, &data, &tests.open, &tests.hidden)?;
            if problems.is_empty() {
                let bench = job.bench(&inp.sealed, CHECK_S);
                problems = self.tester.check(&bench, &tests.parts(), &inp.folder);
                job.run.beat(None, None)?;      // a stop during the check is seen before the attempt is closed
            }
            only_landed = false;
        }
        let summary = if problems.is_empty() { meta.open_description.clone() } else { problems.join("; ") };
        let outcome = if problems.is_empty() { "pass" } else { "error" };
        self.engine.store.finish_attempt(attempt, outcome, result.cost_usd, &short(&summary, 500))?;
        job.run.beat(None, None)?;
        Ok((tests, meta, problems, only_landed))
    }

    /// What is wrong with a test the checker wrote, before it is run. Each problem goes back to it (§5.5 W).
    pub(crate) fn test_problems(&self, job: &Job, inp: &Inputs, data: &Value, open: &Files, hidden: &Files) -> Flow<Vec<String>> {
        let mut problems = Vec::new();
        let described = ["open_description", "hidden_description"].iter().all(|key| !text_of(data, key).trim().is_empty());
        if !described {
            problems.push("Say in open_description and hidden_description what your test checks.".into());
        }
        let sealed: Vec<Vec<u8>> = self.sealed_forms(job, &inp.folder)?.into_iter().flatten().collect();
        for (name, text) in open {       // makers read the open part, so it may not carry a hidden item
            let raw = text.as_bytes();
            if text.contains(CANARY) || sealed.iter().any(|form| factory_engine::contains(raw, form)) {
                problems.push(format!("{name} in the open part holds the canary or a sealed item. \
                                       Makers read the open part, so only hidden files may."));
            }
        }
        if let Some((earlier, decisions_covered, cases_covered)) = self.stored_test(job)?
            && text_of(data, "unchanged_because").trim().is_empty()
        {
            // a new case or decision asks for a change (§5.5 W); a moved input alone does not, and a changed ruler
            // only asks to test the result again
            let reopened = inp.rerun.as_ref().and_then(|r| r["reopened"].as_array()).into_iter().flatten();
            let asked = decisions_covered < inp.decisions.len() as i64 || cases_covered < inp.cases.len() as i64
                || reopened.into_iter().any(|reason| !py::truthy(&reason["ruler"]));
            if asked && *open == earlier.open && *hidden == earlier.hidden {
                problems.push("You left the test as it was. Cover what is new, or say in unchanged_because why the test \
                               already covers it.".into());
            }
        }
        Ok(problems)
    }

    /// The test the store holds for the task, with how many decisions and cases it covers. None before its first test.
    fn stored_test(&self, job: &Job) -> Flow<Option<(Tests, i64, i64)>> {
        let open_e = self.engine.store.latest_with_hidden(job.oid(), "tests", &open_key(job.tid()))?;
        let hid_e = self.engine.store.latest_with_hidden(job.oid(), "tests", &hidden_key(job.tid()))?;
        let (Some(open_e), Some(hid_e)) = (open_e, hid_e) else { return Ok(None) };
        let test = Tests { open: files_of(&open_e.value["files"]), hidden: files_of(&hid_e.value["files"]), description: String::new() };
        let decisions = open_e.value["decisions_covered"].as_i64().unwrap_or(0);
        let cases = open_e.value["cases_covered"].as_i64().unwrap_or(0);
        Ok(Some((test, decisions, cases)))
    }

    /// Registers the rulers the checker wrote (§5.5 A). Returns (problems for the next call, only_landed).
    ///
    /// A program that is no tool of this task never comes under tools/, so a test that looks for it there can never pass.
    /// It goes beside the open part instead, and the checker is told.
    fn rulers(&self, job: &Job, inp: &mut Inputs, workdir: &Path, data: &Value, open: &mut Files) -> Flow<(Vec<String>, bool)> {
        let mut problems = Vec::new();
        let mut refused = Vec::new();
        let mut touched = false;
        for ruler in data["rulers"].as_array().into_iter().flatten().filter(|r| r.is_object()) {
            let given = text_of(ruler, "name");
            let name = tool_name(&given);
            if !job.task.tools.contains(&name) {
                let source = inside(workdir, &text_of(ruler, "file"));
                let file = source.as_deref().and_then(Path::file_name).map(|f| f.to_string_lossy().into_owned());
                let text = source.and_then(|path| fs::read(path).ok()).map(|bytes| py::universal_newlines(&bytes));
                let mut problem = format!("{given} is no tool of this task, so it cannot become a ruler and will not be under \
                                           tools/. A program that only your test needs belongs beside the test.");
                if let (Some(file), Some(text)) = (file.filter(|f| f.ends_with(".py")), text) {
                    problem += &format!(" It now lies there as tests/open/{file}. Write the same file into tests/hidden/ when \
                                         that part needs it, let both parts take it from beside themselves, and do not list it \
                                         under rulers.");
                    open.entry(file).or_insert(text);
                }
                problems.push(problem);
                continue;
            }
            let rec = &inp.tools_index[name.as_str()];
            if self.tools.may_change(&job.task, &name) || rec["status"].as_str() != Some("missing") {
                continue;                // the maker's own work, or there already
            }
            touched = true;
            let Some(source) = inside(workdir, &text_of(ruler, "file")) else {
                problems.push(format!("The ruler {name} has no file under your folder."));
                continue;
            };
            let self_test = self.tester.selftest(&job.bench(&Files::new(), RULER_SELFTEST_S), &source).filter(|p| !p.is_empty());
            job.run.beat(None, None)?;          // a stop during the self-test is seen before it counts as a failure
            if let Some(problem) = self_test {
                problems.push(format!("The ruler {name} failed its self-test: {problem}"));
                continue;
            }
            let description = text_of(ruler, "description");
            if self.engine.register_ruler(job.oid(), job.tid(), &name, &source, &description)? {
                continue;
            }
            let file = source.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            refused.push(format!("The ruler {name} {LANDED}{name}/{file}."));
        }
        if touched {
            let mat = self.tools.materialize(job.oid(), &self.engine.store, &inp.folder.join("tools"), &job.task.tools)?;
            inp.tools_index = mat.index;
            inp.expected = mat.expected;
        }
        let only_landed = !refused.is_empty() && problems.is_empty();
        problems.extend(refused);
        Ok((problems, only_landed))
    }

    /// Tests the result of the last post again, as it is, on the inputs as they are now. If it passes it is posted
    /// again unchanged and nothing is made, so nothing that stands on it moves. The outcome is None when the maker is
    /// needed: then its prompt says what failed. That is not a failed try. A fault repairs the test first (§5.5 Y).
    /// `tests` is the test the try goes on with: a repair replaces it.
    pub(crate) fn recheck(&self, job: &Job, inp: &mut Inputs, tests: &mut Tests) -> Flow<Option<Outcome>> {
        let Some(mut ap) = self.earlier(job, inp)? else { return Ok(None) };
        job.run.beat(Some(Step::Test), Some(0.2))?;
        let attempt = Attempt::new(job.oid(), job.tid(), inp.n, 0, "recheck", ap.folder.to_string_lossy().into_owned());
        ap.attempt_id = Some(self.engine.store.start_attempt(&attempt)?);
        if let Err(halt) = self.test_with_repair(job, inp, tests, &mut ap) {
            if matches!(halt, Halt::TryFailed { .. }) || halt.is_unavailable() {
                self.finish_attempts(std::slice::from_mut(&mut ap), true)?;
            }
            return Err(halt);
        }
        if ap.fault.is_some() {          // broke again after its repair: the maker is needed
            ap.fail("The earlier result could not be judged.", Mark::Fail);
        }
        if self.engine.restart_requested(job.oid(), job.tid())? {
            self.finish_attempts(std::slice::from_mut(&mut ap), true)?;
            self.engine.begin_rerun(job.oid(), job.tid())?;
            return Ok(Some(Outcome::Restart));
        }
        if ap.mark == Mark::Pass {
            if job.tid() == CLOSING_TASK && !self.closed_by_council(job, &ap, true)? {
                self.finish_attempts(std::slice::from_mut(&mut ap), false)?;
                return Ok(Some(Outcome::Stop));
            }
            let out = self.post(job, inp, std::slice::from_mut(&mut ap), 0, true)?;
            if matches!(out, Outcome::Post) {
                return Ok(Some(out));
            }
        }
        if let Some(rerun) = inp.rerun.as_mut().and_then(Value::as_object_mut) {
            rerun.insert("fails".into(), json!(ap.case));
        }
        self.finish_attempts(std::slice::from_mut(&mut ap), false)?;
        Ok(None)
    }

    /// Tests the earlier result; if its test breaks, the checker repairs the test once and it is tested again.
    fn test_with_repair(&self, job: &Job, inp: &mut Inputs, tests: &mut Tests, ap: &mut Approach) -> Flow<()> {
        self.test_one(job, inp, tests, ap)?;
        if let Some(fault) = ap.fault.clone() {
            *tests = self.repair(job, inp, tests, &fault)?;
            ap.fault = None;
            ap.mark = Mark::Running;
            ap.case = None;
            self.test_one(job, inp, tests, ap)?;
        }
        Ok(())
    }

    /// The last post as an approach, in the folder where it was made. None when the task never posted, when it was
    /// reopened to be made differently, or when its files are gone or are not the posted ones any more.
    fn earlier(&self, job: &Job, inp: &Inputs) -> Flow<Option<Approach>> {
        let attempt = self.engine.last_post(job.oid(), job.tid())?;
        let Some(rerun) = inp.rerun.as_ref() else { return Ok(None) };
        let Some(attempt) = attempt else { return Ok(None) };
        if rerun["reopened"].as_array().into_iter().flatten().any(|r| !py::truthy(&r["ruler"])) {
            return Ok(None);
        }
        let mut ap = Approach::new(0, attempt.workdir.clone());
        ap.earlier = true;
        for art in rerun["previous"]["artifacts"].as_array().into_iter().flatten() {
            let Some(path) = inside(&ap.folder, &text_of(art, "name")) else { return Ok(None) };
            let same = sha256_file(&path).ok().is_some_and(|digest| art["sha256"].as_str() == Some(digest.as_str()));
            if !same {
                return Ok(None);
            }
        }
        let Ok(text) = fs::read_to_string(ap.folder.join(ANSWER_FILE)) else { return Ok(None) };
        let Ok(answer) = py::loads(&text) else { return Ok(None) };
        ap.answer = Some(answer);        // tested whole (§5.5 U); post leaves what it asked for out again
        ap.summary = "The earlier result still holds.".into();
        Ok(Some(ap))
    }
}

/// The last lines of a checker transcript: what the tests check, in the checker's own words.
fn summary_lines(meta: &Meta) -> Vec<String> {
    vec![format!("summary (open): {}", short(&meta.open_description, 300)),
         format!("summary (hidden): {}", short(&meta.hidden_description, 300))]
}
