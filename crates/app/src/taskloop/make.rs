//! MAKE: the unlike approaches, each in its own folder (DESIGN §5.1, §5.5 D, L), all at once or one after another.

use super::files;
use super::judge::whole;
use super::read::text;
use super::{Approach, CAP_CASE, FailKind, Flow, Halt, Inputs, Job, Mark, P8_BREACH, REJECTED_AGAIN, TaskLoop, Tests, short};
use factory_agents::prompts::{self, MakerPrompt};
use factory_agents::testrun;
use factory_core::contracts::{AgentCall, AgentResult, Attempt, MAKER_SCHEMA, Step, TaskDef, schema_problem};
use factory_core::store::Find;
use factory_core::util::sha256_file;
use factory_core::{Error, py};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::PathBuf;

/// A checker or a red team always gets at least this much.
const CHECK_USD: f64 = 1.0;
/// The folder with what the last try left, and in it the text of how that try ended.
pub(crate) const EARLIER: &str = "earlier";
const ENDED: &str = "ended.txt";
/// The maker's answer as it was given, kept for the next try.
const GIVEN: &str = "given.json";

impl TaskLoop {
    /// Makes the approaches. Halt::TryFailed when the money is used up. One after another
    /// (`Settings::approaches_in_turn`): only the first is made here, the others are Mark::Waiting.
    pub(crate) fn make(&self, job: &Job, inp: &Inputs, tests: &Tests) -> Flow<Vec<Approach>> {
        let remaining = self.remaining(job)?;
        if remaining <= 0.0 {
            return Err(Halt::TryFailed { case: CAP_CASE.into(), kind: FailKind::Finding });
        }
        let count = job.approaches();
        let in_turn = job.settings.approaches_in_turn && count > 1;
        let made = if in_turn { 1 } else { count };
        let mut approaches: Vec<Approach> = (0..count).map(|a| Approach::new(a, inp.folder.join(format!("approach-{a}")))).collect();
        for ap in approaches.iter_mut().skip(made) {
            ap.mark = Mark::Waiting;
        }
        for ap in &approaches[..made] {
            self.prepare(job, ap, inp, tests)?;
        }
        let budget = (remaining / count as f64).max(0.01);
        job.run.beat(Some(Step::Make), Some(0.2))?;
        let results = self.make_all(job, inp, &mut approaches[..made], tests, budget);
        let mut unavailable = None;
        for result in results {
            match result {
                Ok(()) => {}
                Err(halt) if halt.is_unavailable() => {
                    unavailable.get_or_insert(halt);      // the others finish first; then the task is held (§5.5 E)
                }
                Err(other) => return Err(other),
            }
        }
        if let Some(halt) = unavailable {
            self.finish_attempts(&mut approaches, true)?;
            return Err(halt);
        }
        job.run.beat(None, Some(0.8))?;
        Ok(approaches)
    }

    /// Makes one waiting approach, with its share of the money that is left (`left`: how many are still to be made, this one
    /// too). False when there is no money for it: then it stays waiting.
    pub(crate) fn make_next(&self, job: &Job, inp: &Inputs, tests: &Tests, ap: &mut Approach, left: usize) -> Flow<bool> {
        let remaining = self.remaining(job)?;
        if remaining <= 0.0 {
            return Ok(false);
        }
        ap.mark = Mark::Running;
        self.prepare(job, ap, inp, tests)?;
        job.run.beat(Some(Step::Make), Some(0.2))?;
        let budget = (remaining / left.max(1) as f64).max(0.01);
        self.make_one(job, inp, ap, tests, budget)?;
        Ok(true)
    }

    /// The approach folder: inputs/, tools/, the open tests, the cases, outputs/ and the previous run's files.
    pub(crate) fn prepare(&self, job: &Job, ap: &Approach, inp: &Inputs, tests: &Tests) -> Flow<()> {
        let kept = self.keep_earlier(job, ap, inp)?;
        files::reset(&ap.folder)?;
        if let Some(kept) = kept {
            fs::rename(kept, ap.folder.join(EARLIER))?;
        }
        for sub in ["inputs", "tools"] {
            testrun::copy_folder(&inp.folder.join(sub), &ap.folder.join(sub))?;
        }
        let open = ap.folder.join("tests").join("open");
        files::write_files(&open, &tests.open, true)?;
        fs::create_dir_all(&open)?;
        testrun::put_made(&open)?;      // the one way a test runs what was made (§5.5 Y)
        files::dump(&ap.folder.join("cases").join("cases.json"), &json!(inp.cases))?;
        fs::create_dir_all(ap.folder.join("outputs"))?;
        self.copy_previous(job, ap, inp)
    }

    /// One maker call. Sets the approach's answer or its failure. An unavailable agent closes the attempt and halts.
    pub(crate) fn make_one(&self, job: &Job, inp: &Inputs, ap: &mut Approach, tests: &Tests, budget: f64) -> Flow<()> {
        ap.answer = None;
        ap.case = None;
        ap.mark = Mark::Running;
        ap.cost = 0.0;
        ap.summary.clear();
        let decisions = self.engine.decisions(job.oid(), job.tid())?;
        let mut stopped = self.stopped(job, inp)?;
        stopped.extend(job.memory_notes.lock().iter().cloned());
        let asked = self.engine.asked_for(job.oid(), job.tid())?;
        let earlier = fs::read_to_string(ap.folder.join(EARLIER).join(ENDED)).ok();
        let tasks: Vec<TaskDef> = self.engine.task_defs(job.oid())?.values().cloned().collect();
        let prompt = prompts::maker_prompt(&MakerPrompt {
            task: &job.task, order: &job.order, info: &inp.info, tools_index: &inp.tools_index, cases: &inp.cases,
            approach: ap.index, approach_hint: inp.hint.as_deref(), decisions: &decisions, rerun: inp.rerun.as_ref(),
            open_description: &tests.description, machine: Some(&job.machine), web: job.web, approaches: job.approaches(),
            minutes: Some(job.settings.agent_timeout_s / 60.0), budget_usd: Some(budget),
            blueprint_raw: Some(&self.blueprint().raw), stopped: &stopped, asked: &asked, tasks: &tasks,
            in_turn: job.settings.approaches_in_turn && job.approaches() > 1, earlier: earlier.as_deref(),
        });
        files::write(&ap.folder.join("TASK.md"), &prompt)?;
        let attempt = Attempt::new(job.oid(), job.tid(), inp.n, ap.index as i64, "maker", ap.folder.to_string_lossy());
        ap.attempt_id = Some(self.engine.store.start_attempt(&attempt)?);
        let mut call = AgentCall::new("maker", job.oid(), job.tid(), prompt, ap.folder.clone());
        call.schema = Some((*MAKER_SCHEMA).clone());
        call.timeout_s = job.settings.agent_timeout_s;
        call.max_budget_usd = Some(budget);
        call.cancel = Some(job.run.cancel.clone());
        call.web = job.web;
        call.meta = self.maker_meta(job, inp, ap.index, &decisions);
        call.deny_paths = self.maker_deny(job, inp, ap.index)?;
        call.read_paths = job.needs.clone().unwrap_or_default();
        let emitter = self.emitter(job, ap.index);
        let on_line = |line: &str| emitter.say(line);
        let result = job.maker.run(&call, Some(&on_line));
        ap.cost = result.cost_usd;
        self.book(job, &result)?;
        job.run.beat(None, None)?;
        if result.unavailable {
            return self.unavailable(ap, &result);
        }
        let data = result.data.as_ref().filter(|d| d.is_object());
        let Some(data) = data.filter(|_| result.ok) else {
            let error = result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or("it gave no answer");
            ap.fail(format!("The maker stopped: {}", short(error, 300)), Mark::Error);
            return Ok(());
        };
        ap.answer = Some(data.clone());
        ap.summary = text(&data["summary"]);
        if let Some(what) = self.breached(job, &ap.folder)? {
            return self.breach(job, ap, what);
        }
        if self.p8_hit(job, &ap.folder)? {
            return self.breach(job, ap, P8_BREACH);
        }
        if let Some(problem) = answer_problem(data) {
            ap.answer = None;
            ap.fail(format!("The maker's answer is not valid: {problem}."), Mark::Error);
            return Ok(());
        }
        let page = self.engine.home_page(job.oid(), job.tid())?;
        let given = whole(data, job.task.rung.as_deref(), page.as_deref());
        files::dump(&ap.folder.join(GIVEN), &given)?;
        ap.answer = Some(given);
        if let Some(report) = self.rejected_again(job, inp, ap)? {
            ap.answer = None;                 // nothing of these files is posted or tested again (round 6)
            ap.fail(format!("{REJECTED_AGAIN}{report}"), Mark::Error);
        }
        Ok(())
    }

    /// The task's tools that are still missing: the rulers its checker writes (ruler), or what its maker builds.
    pub(crate) fn missing(&self, job: &Job, inp: &Inputs, ruler: bool) -> Vec<String> {
        job.task.tools.iter()
            .filter(|name| {
                self.tools.may_change(&job.task, name) != ruler
                    && inp.tools_index.get(name.as_str()).and_then(|t| t.get("status")).and_then(Value::as_str) == Some("missing")
            })
            .cloned()
            .collect()
    }

    /// What one call may still spend: never less than a cent.
    pub(crate) fn budget(&self, job: &Job) -> Flow<f64> {
        Ok(self.remaining(job)?.max(0.01))
    }

    /// What a checker or a red team may spend: enough to finish, also when the task's money is nearly used up. A check that
    /// is cut short throws away the make it checks (PILOT-LOG.md, F2).
    pub(crate) fn check_budget(&self, job: &Job) -> Flow<f64> {
        Ok(self.remaining(job)?.max(CHECK_USD))
    }

    /// Makes every approach given: one thread each when there are several (§5.5 D). Waits for all of them.
    fn make_all(&self, job: &Job, inp: &Inputs, approaches: &mut [Approach], tests: &Tests, budget: f64) -> Vec<Flow<()>> {
        if let [only] = &mut approaches[..] {
            return vec![self.make_one(job, inp, only, tests, budget)];
        }
        std::thread::scope(|scope| {
            let threads: Vec<_> = approaches.iter_mut()
                .map(|ap| scope.spawn(move || self.make_one(job, inp, ap, tests, budget)))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
        })
    }

    /// What the task may still spend: the smaller of its own cap's rest and its stage's (round 7).
    fn remaining(&self, job: &Job) -> Flow<f64> {
        Ok(self.engine.money_left(job.oid(), job.tid())?)
    }

    /// Closes the approach's attempt as expired and holds the task (§5.5 E). Its cost is booked already.
    fn unavailable(&self, ap: &mut Approach, result: &AgentResult) -> Flow<()> {
        let reason = short(result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or(super::UNAVAILABLE_REASON), 300);
        if let Some(id) = ap.attempt_id.take() {
            self.engine.store.finish_attempt(id, "expired", ap.cost, &reason)?;
        }
        Err(Halt::Err(Error::Unavailable { reason, retry_at: result.retry_at, cost_usd: 0.0 }))
    }

    /// Puts what the last try of this approach left aside, for the next maker's earlier/ folder: its outputs, its answer and
    /// how it ended. So the next maker repairs it, instead of making everything anew (PILOT-LOG.md, F3). Also a try that was
    /// cut short, by a usage limit or its own time, hands on what it had. None when there is none since the last pass, or when
    /// it broke a rule: such work is never handed on.
    fn keep_earlier(&self, job: &Job, ap: &Approach, inp: &Inputs) -> Flow<Option<PathBuf>> {
        let mut last = None;
        for a in self.engine.store.attempts(job.oid(), Some(job.tid()))?.into_iter().rev() {
            if a.role != "maker" || a.approach != ap.index as i64 {
                continue;
            }
            let folder = PathBuf::from(&a.workdir);
            if a.outcome == "pass" {
                break;               // a posted result: a rerun finds it in previous/
            }
            if a.outcome != "void" && fs::read_dir(folder.join("outputs")).is_ok_and(|mut d| d.next().is_some()) {
                last = Some((a, folder));
                break;
            }
        }
        let Some((attempt, folder)) = last else { return Ok(None) };
        let kept = inp.folder.join(format!("{EARLIER}-{}", ap.index));
        files::reset(&kept)?;
        testrun::copy_folder(&folder.join("outputs"), &kept.join("outputs"))?;
        if folder.join(GIVEN).is_file() {
            files::copy(&folder.join(GIVEN), &kept.join("answer.json"))?;
        }
        let ended = match attempt.outcome.as_str() {
            "fail" => attempt.summary.clone(),
            "running" | "expired" => format!("it was cut short before it was finished. {}", attempt.summary),
            _ => format!("it stopped. {}", attempt.summary),
        };
        // a try that was cut short gave no answer: the one it had been handed itself goes on, with the reason that came with it
        let before = folder.join(EARLIER);
        let ended = match fs::read_to_string(before.join(ENDED)) {
            Ok(older) if !kept.join("answer.json").exists() && before.join("answer.json").is_file() => {
                files::copy(&before.join("answer.json"), &kept.join("answer.json"))?;
                format!("{} answer.json is from the try before it, which ended like this: {}", ended.trim(), older.trim())
            }
            _ => ended,
        };
        files::write(&kept.join(ENDED), short(&ended, 700).trim())?;
        Ok(Some(kept))
    }

    /// The previous run's files, read-only, in previous/ (§5.5 D): the rerun's artifacts, and the library blocks this
    /// task offered (§5.5 X). A file listed twice is copied once: the artifact comes first and wins.
    fn copy_previous(&self, job: &Job, ap: &Approach, inp: &Inputs) -> Flow<()> {
        let previous = ap.folder.join("previous");
        let mut arts: Vec<Value> = inp.rerun.as_ref()
            .and_then(|r| r["previous"]["artifacts"].as_array().cloned())
            .unwrap_or_default();
        if inp.rerun.is_some() {
            arts.extend(self.offered_files(job)?);
        }
        for art in arts.iter().filter(|a| a.is_object()) {
            let Some(rel) = files::rel_name(&text(&art["name"])) else { continue };
            let src = self.runs_dir.join(job.oid()).join(text(&art["path"]));
            let target = previous.join(&rel);
            if src.is_file() && !target.exists() {
                files::copy_read_only(&src, &target)?;
            }
        }
        Ok(())
    }

    /// The files of every library block this task offered, as the library page holds them (§5.5 X).
    fn offered_files(&self, job: &Job) -> Flow<Vec<Value>> {
        let mut found = Vec::new();
        for e in self.engine.store.entries(job.oid(), "library", Find::default())? {
            if !e.value.is_object() || e.value["task"].as_str() != Some(job.tid()) {
                continue;
            }
            if let Some(listed) = e.value["files"].as_array() {
                found.extend(listed.iter().filter(|f| f.is_object()).cloned());
            }
        }
        Ok(found)
    }

    /// The texts of the earlier tries that ended void or error, for the next makers only (no test comes from them).
    /// Newest first, back to the last pass; each text once; at most the last three; oldest first.
    fn stopped(&self, job: &Job, inp: &Inputs) -> Flow<Vec<String>> {
        let mut texts: Vec<String> = Vec::new();
        for a in self.engine.store.attempts(job.oid(), Some(job.tid()))?.iter().rev() {
            if a.try_n >= inp.n {
                continue;
            }
            if a.role == "maker" && a.outcome == "pass" {
                break;
            }
            let failed = a.outcome == "void" || a.outcome == "error";
            if (a.role == "maker" || a.role == "redteam") && failed && !texts.contains(&a.summary) {
                texts.push(a.summary.clone());
            }
        }
        texts.truncate(3);
        texts.reverse();
        Ok(texts)
    }

    /// The foundry's report when the task was reopened by its rejection and this maker's files are exactly the ones
    /// it rejected (same names, same sha256). None otherwise (round 6). Such an approach fails before any test.
    pub(crate) fn rejected_again(&self, job: &Job, inp: &Inputs, ap: &Approach) -> Flow<Option<String>> {
        let Some(rerun) = inp.rerun.as_ref() else { return Ok(None) };
        let outside = self.engine.task_defs(job.oid())?;
        let mut reopened = rerun["reopened"].as_array().into_iter().flatten();
        let reason = reopened.find(|r| {
            r["by"].as_str().and_then(|by| outside.get(by)).is_some_and(|task| task.kind == "outside")
        });
        let Some(reason) = reason else { return Ok(None) };
        let Some(answer) = &ap.answer else { return Ok(None) };
        let mut previous: IndexMap<String, Value> = IndexMap::new();
        let mut whole_list = true;
        for a in rerun["previous"]["artifacts"].as_array().into_iter().flatten() {
            match files::rel_name(&text(&a["name"])) {
                Some(rel) => {
                    previous.insert(rel, a["sha256"].clone());
                }
                None => whole_list = false,
            }
        }
        let mut now: IndexMap<String, String> = IndexMap::new();
        for name in answer["artifacts"].as_array().into_iter().flatten() {
            let Some(rel) = files::rel_name(&py::str_of(name)) else { return Ok(None) };
            let Some(path) = files::inside(&ap.folder.join("outputs"), &rel) else { return Ok(None) };
            now.insert(rel, sha256_file(&path)?);
        }
        let same = whole_list
            && now.len() == previous.len()
            && now.iter().all(|(rel, sha)| previous.get(rel) == Some(&json!(sha)));
        Ok(same.then(|| text(&reason["argument"])))
    }

    /// What the maker's call carries besides its prompt: the task, the try, the approach and what it stands on.
    fn maker_meta(&self, job: &Job, inp: &Inputs, index: usize, decisions: &[Value]) -> Map<String, Value> {
        json!({
            "kind": job.task.kind, "rung": job.task.rung, "try": inp.n, "approach": index,
            "council_rule": job.task.council, "decision": decisions.last(), "decisions": decisions.len(),
            "guessed": inp.info.guessed, "writes": job.task.writes, "missing_tools": self.missing(job, inp, false),
            "lower": super::read::lower_entries(&job.task, &inp.info), "seal": job.task.tools.iter().any(|t| t == "seal-tests"),
            "run": inp.runs(),
        })
        .as_object()
        .cloned()
        .unwrap_or_default()
    }
}

/// Why a maker's answer cannot be tested or posted, in plain words. None when it is well formed (§5.4). A part
/// that is left out counts as empty.
pub(crate) fn answer_problem(answer: &Value) -> Option<String> {
    let mut schema = (*MAKER_SCHEMA).clone();
    schema["required"] = json!([]);
    schema_problem(answer, &schema, "")
}
