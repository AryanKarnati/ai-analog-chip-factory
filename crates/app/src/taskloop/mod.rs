//! One task's loop (DESIGN.md §5, §5.0, §5.1, §5.3, §5.4, §5.5): claim, read, test first, make, test, post, and the branches.
//!
//! `TaskLoop::run` works one claimed task. It never fails: a lost lease or a cancel stops the run quietly, an unavailable
//! agent holds the task (§5.5 E), and any other error is given to `Engine::give_up` (lease released, error counted).
//!
//! The parts, one file each: `read` (what a try reads), `testfirst` (the test is written, checked and repaired, and the
//! earlier result is tested again), `make`, `fence` (what agents may not read, and the scans for what they read anyway),
//! `judge` (tests, decisions, rulers, the red team, the post), `outside` (the foundry) and `files` (small file helpers).

mod fence;
mod files;
mod judge;
mod make;
mod outside;
mod read;
mod testfirst;

#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests_councils;
#[cfg(test)]
mod tests_basics;

#[cfg(test)]
mod tests_reruns;

#[cfg(test)]
mod tests_rules;
#[cfg(test)]
mod tests_judge;

use factory_agents::council::{Council, Decide, Question};
use factory_agents::foundry::{FoundryFactory, make_foundry};
use factory_agents::machine::Machine;
use factory_agents::prompts::{self, CouncilContext};
use factory_agents::testrun::{self, Bench, Files, Jail, Part};
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{
    AgentBackend, AgentResult, BackendFactory, COUNCIL_CAP_OPTIONS, InputsInfo, MAX_COUNCILS_PER_RUN, OrderRow, OrderStatus,
    Settings, Step, TaskDef, TaskState, TestOutcome,
};
use factory_core::tools::ToolRegistry;
use factory_core::util::Signal;
use factory_core::{Error, Result, py};
use factory_engine::Engine;
use factory_guard::{GB, Guard};
use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// At most one forwarded agent line per approach every this often.
const EVENT_GAP: Duration = Duration::from_secs(2);
/// At most one progress beat per approach every this often.
const BEAT_GAP: Duration = Duration::from_millis(500);
/// The end of the guard's sentence for a job that has to wait. Such a line always reaches the order's log.
const WAITS: &str = "waits for free memory. It starts by itself.";
const PARKED: &str = "The order is parked.";

pub(crate) const CHECKER_CASE: &str = "The checker did not write a runnable test.";
pub(crate) const CAP_CASE: &str = "The spend cap is used up.";
pub(crate) const BREACH: &str = "P5 breach: a maker reached a hidden test.";
/// What a try says when the agent service could not be reached and gave no reason of its own.
pub(crate) const UNAVAILABLE_REASON: &str = "The agent service is unavailable.";
pub(crate) const SEALED_BREACH: &str = "P5 breach: the maker's files hold test items that are sealed. Items this task needs must be \
                                        drawn from another source or with another seed.";
pub(crate) const P8_BREACH: &str = "P8 breach: a maker reached the factory's controls.";
pub(crate) const P8_RED_BREACH: &str = "P8 breach: a red team reached the factory's controls.";
pub(crate) const NO_VERDICT: &str = "The red team gave no verdict.";
/// What an attempt that a stopped or failed run left open says.
pub(crate) const STOPPED_TEXT: &str = "The run stopped before this attempt ended.";
pub(crate) const REJECTED_AGAIN: &str = "These are the very files the foundry rejected. Change what its report names: ";
/// A posted answer, kept in its approach folder for the next rerun (§5.5 U).
pub(crate) const ANSWER_FILE: &str = "answer.json";

/// Why a step ended before its end.
#[derive(Debug)]
pub(crate) enum Halt {
    /// The run must stop quietly: the lease was lost or the run was cancelled.
    Stop,
    /// A try failed before or during making; `case` says why.
    TryFailed { case: String, kind: FailKind },
    /// Anything else. `Error::Unavailable` holds the task, every other error gives it up.
    Err(Error),
}
pub(crate) type Flow<T> = std::result::Result<T, Halt>;

impl From<Error> for Halt {
    fn from(e: Error) -> Halt {
        if matches!(e, Error::LeaseLost(_)) { Halt::Stop } else { Halt::Err(e) }
    }
}
impl From<std::io::Error> for Halt {
    fn from(e: std::io::Error) -> Halt {
        Halt::Err(e.into())
    }
}
impl Halt {
    /// An agent service was away: the task is held, not failed (§5.5 E).
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Halt::Err(Error::Unavailable { .. }))
    }
}

/// What `Engine::fail_try` gets for a failed try. In this order the failing approaches of a try reach the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FailKind {
    /// a test found it: it becomes a case, and the next checker makes a test of it
    Case,
    /// journaled, but no test comes from it
    Finding,
    /// a breach, already journaled
    Void,
}
impl FailKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailKind::Case => "case",
            FailKind::Finding => "finding",
            FailKind::Void => "void",
        }
    }
}

/// How one try ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    Post,
    /// the inputs moved: the same try starts again
    Restart,
    /// the order was parked, or the task was let go
    Stop,
    Fail(Failure),
}

#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub n: i64,
    pub case: String,
    pub attempt_id: Option<i64>,
    pub kind: FailKind,
    /// the failing maker's summary, for a council that decides after the retries (§5.5 V)
    pub report: String,
}
impl Failure {
    fn new(n: i64, case: impl Into<String>, kind: FailKind) -> Failure {
        Failure { n, case: case.into(), attempt_id: None, kind, report: String::new() }
    }
}

/// What one try read: its number, its folder, the input provenance, the tools, the cases, the hint, the earlier run's
/// result, the council's decisions and the sealed items of the order (§5.5 D, B, H).
pub(crate) struct Inputs {
    pub n: i64,
    pub folder: PathBuf,
    pub info: InputsInfo,
    /// tools.json as `ToolRegistry::materialize` wrote it
    pub tools_index: Value,
    /// what `ToolRegistry::verify_rulers` compares with
    pub expected: IndexMap<String, String>,
    pub cases: Vec<String>,
    pub hint: Option<String>,
    /// `Engine::rerun_context`, None on the first run. `fails` is added when the earlier result fails its test.
    pub rerun: Option<Value>,
    pub decisions: Vec<Value>,
    /// the hidden items of sealed prompts, by file name
    pub sealed: Files,
    /// how often the checker repaired the test in this try: at most once (§5.5 Y)
    pub repairs: u32,
}
impl Inputs {
    /// How many different results the task has posted so far. 0 on its first run.
    pub fn runs(&self) -> i64 {
        self.rerun.as_ref().and_then(|r| r["version"].as_i64()).unwrap_or(0)
    }
}

/// The open and hidden parts of a task's test, and the open part's description.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Tests {
    pub open: Files,
    pub hidden: Files,
    pub description: String,
}
impl Tests {
    pub fn parts(&self) -> [Part; 2] {
        [("open".into(), self.open.clone()), ("hidden".into(), self.hidden.clone())]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// not made yet: the approaches are made one after another, and this one's turn has not come
    Waiting,
    Running,
    Pass,
    Fail,
    Void,
    Error,
}
impl Mark {
    /// How the attempt's outcome is stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::Waiting | Mark::Running => "expired",
            Mark::Pass => "pass",
            Mark::Fail => "fail",
            Mark::Void => "void",
            Mark::Error => "error",
        }
    }
}

/// One of the unlike makes of a try: its folder, its answer and its result.
#[derive(Debug, Clone)]
pub(crate) struct Approach {
    pub index: usize,
    pub folder: PathBuf,
    pub answer: Option<Value>,
    pub case: Option<String>,
    pub mark: Mark,
    pub attempt_id: Option<i64>,
    pub cost: f64,
    pub summary: String,
    /// the council was asked for this approach's decision (once per run)
    pub decided: bool,
    /// it is the last post, tested again: its tool copies may be older than the rulers
    pub earlier: bool,
    /// the test broke: the checker repairs it, the maker is not blamed (§5.5 Y)
    pub fault: Option<String>,
}
impl Approach {
    pub fn new(index: usize, folder: impl Into<PathBuf>) -> Approach {
        Approach { index, folder: folder.into(), answer: None, case: None, mark: Mark::Running, attempt_id: None, cost: 0.0,
                   summary: String::new(), decided: false, earlier: false, fault: None }
    }
    pub fn fail(&mut self, case: impl Into<String>, mark: Mark) {
        self.case = Some(case.into());
        self.mark = mark;
    }
    /// The test changed: a made approach is tested again. A voided one stays void, whatever was decided.
    pub fn test_again(&mut self) {
        if self.answer.is_some() && self.mark != Mark::Void {
            self.case = None;
            self.mark = Mark::Running;
        }
    }
}

/// Everything one run needs: the lease, the order, the task, the agent backends and what the machine offers.
pub(crate) struct Job {
    pub run: Arc<Run>,
    pub order: OrderRow,
    pub task: TaskDef,
    pub settings: Settings,
    pub maker: Arc<dyn AgentBackend>,
    pub checker: Arc<dyn AgentBackend>,
    /// what the prompts say about this computer: `Machine::facts`, with the model's folder and the memory limit
    pub machine: Value,
    /// what agents and tests may read in the sandbox, or None without one
    pub needs: Option<Vec<String>>,
    pub web: bool,
    /// how the tests of this run start; `Job::bench` fills in the sealed items and the time
    pub tests: Bench,
    /// ruler changes already put to the council in this run: (name, sha256) (§5.5 A)
    pub asked: Mutex<HashSet<(String, String)>>,
    /// programs of this run's agents that were stopped for memory, in words for the next maker
    pub memory_notes: Mutex<Vec<String>>,
}
impl Job {
    pub fn oid(&self) -> &str {
        &self.order.id
    }
    pub fn tid(&self) -> &str {
        &self.task.id
    }
    pub fn loop_id(&self) -> &str {
        &self.run.loop_id
    }
    pub fn bench(&self, sealed: &Files, timeout_s: f64) -> Bench {
        Bench { sealed: sealed.clone(), timeout_s, ..self.tests.clone() }
    }
    /// The approaches of one try: at least one.
    pub fn approaches(&self) -> usize {
        self.settings.approaches.max(1) as usize
    }
}

/// One run's lease keeper: a heartbeat thread, the cancel signal, and the current step and progress.
pub(crate) struct Run {
    pub order_id: String,
    pub task_id: String,
    pub loop_id: String,
    pub cancel: Arc<Signal>,
    /// None only in tests: a run without a lease
    engine: Option<Arc<Engine>>,
    at: Mutex<(Step, Option<f64>)>,
    done: Signal,
    pulse: Mutex<Option<JoinHandle<()>>>,
}
impl Run {
    pub fn new(engine: Option<Arc<Engine>>, order_id: &str, task_id: &str, loop_id: &str) -> Arc<Run> {
        Arc::new(Run { order_id: order_id.into(), task_id: task_id.into(), loop_id: loop_id.into(), cancel: Arc::new(Signal::new()),
                       engine, at: Mutex::new((Step::Claim, Some(0.0))), done: Signal::new(), pulse: Mutex::new(None) })
    }

    /// Starts the heartbeat thread.
    pub fn start(self: &Arc<Self>, every_s: f64) -> Result<()> {
        let run = self.clone();
        let every_s = every_s.max(0.01);
        let beat = move || {
            while !run.done.wait(every_s) {
                match run.beat(None, None) {
                    Err(Halt::Stop) => return,
                    _ => continue,      // an engine hiccup is retried on the next beat
                }
            }
        };
        let thread = std::thread::Builder::new().name(format!("heartbeat-{}", self.task_id)).spawn(beat)?;
        *self.pulse.lock() = Some(thread);
        Ok(())
    }

    /// Stops the heartbeat thread. May be called more than once.
    pub fn stop(&self) {
        self.done.set();
        let thread = self.pulse.lock().take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }

    /// Publishes the step and progress on the lease. Halt::Stop when the lease is lost or the run was cancelled.
    pub fn beat(&self, step: Option<Step>, progress: Option<f64>) -> Flow<()> {
        let (step, progress) = {
            let mut at = self.at.lock();
            *at = (step.unwrap_or(at.0), progress.or(at.1));
            *at
        };
        if self.cancel.is_set() {
            return Err(Halt::Stop);
        }
        let Some(engine) = &self.engine else { return Ok(()) };
        if engine.heartbeat(&self.order_id, &self.task_id, &self.loop_id, step, progress)? {
            return Ok(());
        }
        self.cancel.set();
        Err(Halt::Stop)
    }
}

/// Forwards one approach's agent events: progress into the lease, and one log line every EVENT_GAP.
pub(crate) struct Emitter<'a> {
    engine: &'a Engine,
    job: &'a Job,
    index: usize,
    last: Mutex<(Option<Instant>, Option<Instant>)>,
}
impl Emitter<'_> {
    pub fn say(&self, line: &str) {
        static WORKING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"working.*?(\d+)%").expect("a valid pattern"));
        if line.ends_with(WAITS) {
            return note_wait(self.engine, self.job, line);
        }
        let old_enough = |last: Option<Instant>, gap: Duration| last.is_none_or(|t| t.elapsed() >= gap);
        let mut last = self.last.lock();
        if let Some(m) = WORKING.captures(line)
            && old_enough(last.1, BEAT_GAP)
        {
            last.1 = Some(Instant::now());
            let percent = m[1].parse::<u64>().unwrap_or(100).min(100);
            let _ = self.job.run.beat(None, Some(0.2 + 0.6 * percent as f64 / 100.0));   // a stop is seen by the next step
        }
        if !old_enough(last.0, EVENT_GAP) {
            return;
        }
        last.0 = Some(Instant::now());
        drop(last);
        let text = format!("{} a{}: {line}", self.job.tid(), self.index);
        let _ = self.engine.log(self.job.oid(), "agent", &text, Some(self.job.tid()), Some(self.job.loop_id()));
    }
}

fn note_wait(engine: &Engine, job: &Job, line: &str) {
    let _ = engine.log(job.oid(), "memory", line, Some(job.tid()), Some(job.loop_id()));
}

/// How tests are run. The task loop's own tests put a wrapper here.
pub trait RunTests: Send + Sync {
    fn run(&self, bench: &Bench, parts: &[Part], approach_dir: &Path, answer: &Value, base_dir: &Path,
           verify: Option<&dyn Fn(&Path) -> Vec<String>>) -> TestOutcome {
        testrun::run_tests(bench, parts, approach_dir, answer, Some(base_dir), verify)
    }
    fn check(&self, bench: &Bench, parts: &[Part], base_dir: &Path) -> Vec<String> {
        testrun::check_tests(bench, parts, base_dir)
    }
    fn selftest(&self, bench: &Bench, path: &Path) -> Option<String> {
        testrun::selftest_ruler(bench, path)
    }
}
/// The test runner itself.
pub struct Runner;
impl RunTests for Runner {}

/// What the CONTEXT part of a council question says besides the task's own state.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Extra<'a> {
    pub report: &'a str,
    pub note: &'a str,
    /// what each choice does: only for the council after the retries or the spend cap
    pub choices: bool,
    /// the order can go on without this task (§4.8)
    pub optional: bool,
}

/// Runs one claimed task from claim to post, with the test inside (DESIGN.md §5).
pub struct TaskLoop {
    pub(crate) engine: Arc<Engine>,
    pub(crate) tools: Arc<ToolRegistry>,
    pub(crate) runs_dir: PathBuf,
    pub(crate) machine: Arc<Machine>,
    guard: Arc<Guard>,
    backends: BackendFactory,
    council: Arc<dyn Decide>,
    pub(crate) foundry: FoundryFactory,
    pub(crate) tester: Arc<dyn RunTests>,
    /// the cancel signal of every run in flight
    cancels: Mutex<Vec<Arc<Signal>>>,
    /// what this computer offers the agents (DESIGN §7.4), looked up once and then kept
    facts: OnceLock<Value>,
}

impl TaskLoop {
    pub fn new(engine: Arc<Engine>, tools: Arc<ToolRegistry>, runs_dir: &Path, guard: Arc<Guard>, machine: Arc<Machine>,
               backends: BackendFactory) -> TaskLoop {
        let council = Arc::new(Council::new(engine.store.clone(), runs_dir, backends.clone()));
        let here = machine.clone();
        let jobs = guard.clone();
        let foundry: FoundryFactory = Arc::new(move |name, sim, seed| make_foundry(name, sim, seed, &here, &jobs));
        TaskLoop { engine, tools, runs_dir: runs_dir.to_path_buf(), machine, guard, backends, council, foundry,
                   tester: Arc::new(Runner), cancels: Mutex::default(), facts: OnceLock::new() }
    }
    /// Another council, foundry or test runner: for tests.
    pub fn with_council(self, council: Arc<dyn Decide>) -> TaskLoop {
        TaskLoop { council, ..self }
    }
    pub fn with_foundry(self, foundry: FoundryFactory) -> TaskLoop {
        TaskLoop { foundry, ..self }
    }
    pub fn with_tester(self, tester: Arc<dyn RunTests>) -> TaskLoop {
        TaskLoop { tester, ..self }
    }

    pub(crate) fn blueprint(&self) -> &Blueprint {
        &self.engine.blueprint
    }

    // ───────────────────────── entry point ─────────────────────────

    /// Cancels every run in flight (the server or the pool shuts down). Safe from any thread.
    pub fn cancel_all(&self) {
        for cancel in self.cancels.lock().iter() {
            cancel.set();
        }
    }

    /// Works one claimed task. Never fails and never panics.
    pub fn run(&self, order_id: &str, task_id: &str, loop_id: &str) {
        let run = Run::new(Some(self.engine.clone()), order_id, task_id, loop_id);
        self.cancels.lock().push(run.cancel.clone());
        let end = catch_unwind(AssertUnwindSafe(|| self.work(&run)))
            .unwrap_or_else(|panic| Err(Halt::Err(Error::other(panic_text(&*panic)))));
        if end.is_err() {
            self.close_open_attempts(&run);
        }
        match end {
            Ok(()) | Err(Halt::Stop) => {}
            Err(Halt::Err(Error::Unavailable { reason, retry_at, cost_usd })) => self.hold(&run, &reason, retry_at, cost_usd),
            Err(Halt::Err(e)) => self.give_up(&run, e.kind(), &e.to_string()),
            Err(Halt::TryFailed { case, .. }) => self.give_up(&run, "TryFailed", &case),
        }
        self.cancels.lock().retain(|c| !Arc::ptr_eq(c, &run.cancel));
        run.stop();
    }

    fn work(&self, run: &Arc<Run>) -> Flow<()> {
        let task = self.engine.task_def(&run.order_id, &run.task_id)?;
        if task.kind == "person" {
            return Ok(());
        }
        let job = self.job(run, task)?;
        run.start(job.settings.heartbeat_s)?;
        if job.task.kind == "outside" { self.outside(&job) } else { self.tries(&job) }
    }

    pub(crate) fn job(&self, run: &Arc<Run>, task: TaskDef) -> Flow<Job> {
        let order_id = &run.order_id;
        let settings = self.engine.order_settings(order_id)?;
        let order = self.engine.store.get_order(order_id)?.ok_or_else(|| Error::not_found(order_id))?;
        // the dry run's programs are the factory's own and tiny: they are not limited and never wait
        let guard = if settings.live() { self.guard.clone() } else { Guard::off() };
        let needs = self.needs(&settings, &order.form);
        let machine = self.machine_facts(&order.form, &guard);
        let tests = Bench {
            machine: self.machine.clone(), guard, label: task.id.clone(), python: Some(self.machine.lab_python()),
            hidden_root: Some(self.hidden_root(order_id)), sealed: Files::new(), jail: self.jail(needs.as_deref()),
            timeout_s: settings.test_timeout_s, cancel: Some(run.cancel.clone()),
        };
        Ok(Job {
            run: run.clone(), maker: (self.backends)(&settings.maker, &settings)?,
            checker: (self.backends)(&settings.checker, &settings)?, machine, needs,
            web: task.needs_web(), tests, asked: Mutex::default(),
            memory_notes: Mutex::default(), order, task, settings,
        })
    }

    /// What this computer offers the agents, with the order's model folder and the memory limit of one agent.
    fn machine_facts(&self, form: &Value, guard: &Guard) -> Value {
        let mut facts = self.facts.get_or_init(|| self.machine.facts()).clone();
        facts["model"] = json!(self.machine.find_model(form));
        let per_job = guard.limits().per_job;
        if per_job > 0 {
            facts["agent_memory_gb"] = json!(py::round_to(per_job as f64 / GB as f64, 1));
        }
        facts
    }

    /// What agents and tests may read besides their own folder, in the sandbox of a live order (§5.5 K, R). None when
    /// there is no sandbox: the dry run's tests are the factory's own.
    pub(crate) fn needs(&self, settings: &Settings, form: &Value) -> Option<Vec<String>> {
        let boxed = settings.live() && settings.sandbox != "off" && self.machine.sandbox_available();
        boxed.then(|| self.machine.test_needs(Some(form)))
    }

    /// How tests start: in the sandbox when there is one (§5.5 R).
    pub(crate) fn jail(&self, needs: Option<&[String]>) -> Option<Jail> {
        let (machine, hide, needs) = (self.machine.clone(), vec![self.runs_dir.clone()], needs?.to_vec());
        Some(Arc::new(move |root: &Path, shown: &IndexMap<String, PathBuf>| machine.jail(root, &hide, shown, &needs)))
    }

    /// Where hidden tests run: a temp folder under the order's checker folder, never in /tmp (§5.5 J).
    pub(crate) fn hidden_root(&self, order_id: &str) -> PathBuf {
        self.runs_dir.join(order_id).join("checker").join("run")
    }

    /// A run that ended early (a cancel, or an error) closes the attempts it left open as expired: the try was cut short, and
    /// no agent may look as if it still works. Only while the lease is still this run's: another loop's attempts are not
    /// touched.
    fn close_open_attempts(&self, run: &Run) {
        let Ok(state) = self.engine.state(&run.order_id, &run.task_id) else { return };
        if state.lease.as_deref() != Some(run.loop_id.as_str()) {
            return;
        }
        let Ok(attempts) = self.engine.store.attempts(&run.order_id, Some(&run.task_id)) else { return };
        for a in attempts.iter().filter(|a| a.outcome == "running") {
            if let Some(id) = a.id {
                let _ = self.engine.store.finish_attempt(id, "expired", a.cost_usd, STOPPED_TEXT);
            }
        }
    }

    /// An unexpected error: the engine gives the lease back and counts the error.
    fn give_up(&self, run: &Run, kind: &str, text: &str) {
        let text = short(text, 160);
        let reason = if text.is_empty() { kind.to_string() } else { format!("{kind}: {text}") };
        let _ = self.engine.give_up(&run.order_id, &run.task_id, &run.loop_id, &reason);     // the lease may be gone already
    }

    /// An agent service is away: the cost of the call (if any) counts toward the totals, and the engine holds the task
    /// without counting a try or an error (§5.5 E).
    fn hold(&self, run: &Run, reason: &str, retry_at: Option<f64>, cost_usd: f64) {
        if cost_usd > 0.0 && self.engine.add_spend(&run.order_id, &run.task_id, cost_usd, false).is_err() {
            return;
        }
        let _ = self.engine.hold(&run.order_id, &run.task_id, &run.loop_id, reason, retry_at);
    }

    // ───────────────────────── the tries ─────────────────────────

    /// Runs tries until one posts, the order parks, or the run stops.
    fn tries(&self, job: &Job) -> Flow<()> {
        let st = self.engine.state(job.oid(), job.tid())?;
        if st.last_outcome.as_deref() == Some("fail") && self.engine.used_up(job.oid(), &st)? {
            let last_case = self.cases(job)?.pop().unwrap_or_default();
            if !self.council_cap(job, &Failure::new(st.tries, last_case, FailKind::Case))? {
                return Ok(());
            }
        }
        loop {
            let failure = match self.attempt(job)? {
                Outcome::Post | Outcome::Stop => return Ok(()),
                Outcome::Restart => continue,
                Outcome::Fail(failure) => failure,
            };
            let verdict = self.engine.fail_try(job.oid(), job.tid(), job.loop_id(), &failure.case, failure.attempt_id,
                                               failure.kind.as_str())?;
            if verdict != "retry" && !self.council_cap(job, &failure)? {
                return Ok(());
            }
        }
    }

    /// One try: read, test first, make, and judge. A restart is not a failed try.
    pub(crate) fn attempt(&self, job: &Job) -> Flow<Outcome> {
        let state = self.engine.state(job.oid(), job.tid())?;
        let n = state.tries;
        job.run.beat(Some(Step::Read), Some(0.05))?;
        let mut inp = self.read(job, n, state.approach_hint.as_deref())?;
        let (tests, mut approaches) = match self.before_judging(job, &mut inp, &state) {
            Ok(Ready::Made(tests, approaches)) => (tests, approaches),
            Ok(Ready::Ended(outcome)) => return Ok(outcome),
            Err(Halt::TryFailed { case, kind }) => return Ok(Outcome::Fail(Failure::new(n, case, kind))),
            Err(other) => return Err(other),
        };
        if self.engine.restart_requested(job.oid(), job.tid())? {
            return self.start_over(job, &mut approaches);
        }
        match self.judge(job, &mut inp, tests, &mut approaches) {
            Err(Halt::TryFailed { case, kind }) => {
                self.finish_attempts(&mut approaches, false)?;
                Ok(Outcome::Fail(Failure::new(n, case, kind)))
            }
            Err(halt) if halt.is_unavailable() => {
                // Only the approaches not yet tested are expired (Mark::as_str); a tested one keeps its own result and case.
                self.finish_attempts(&mut approaches, false)?;
                Err(halt)
            }
            end => end,
        }
    }

    /// The council's number, the test, and the approaches. The first try of a rerun tests the earlier result before
    /// anything is made (§5.5 U).
    fn before_judging(&self, job: &Job, inp: &mut Inputs, state: &TaskState) -> Flow<Ready> {
        if !self.measure_council(job, inp)? {
            return Ok(Ready::Ended(Outcome::Stop));
        }
        let mut tests = self.testfirst(job, inp)?;
        if inp.n == 1 && state.approach_hint.as_deref().is_none_or(str::is_empty)
            && let Some(outcome) = self.recheck(job, inp, &mut tests)?
        {
            return Ok(Ready::Ended(outcome));
        }
        // an input moved while the test was written: start again now, not after a make that would be thrown away (F18)
        if self.engine.restart_requested(job.oid(), job.tid())? {
            return Ok(Ready::Ended(self.start_over(job, &mut [])?));
        }
        let approaches = self.make(job, inp, &tests)?;
        Ok(Ready::Made(tests, approaches))
    }

    /// The inputs moved while the approaches were made: the same try starts again on the new ones.
    pub(crate) fn start_over(&self, job: &Job, approaches: &mut [Approach]) -> Flow<Outcome> {
        self.finish_attempts(approaches, true)?;
        self.engine.begin_rerun(job.oid(), job.tid())?;
        Ok(Outcome::Restart)
    }

    /// Closes each open attempt with its result. An approach that was never tested is "expired": the try was cut short.
    pub(crate) fn finish_attempts(&self, approaches: &mut [Approach], expired: bool) -> Flow<()> {
        for ap in approaches {
            let Some(id) = ap.attempt_id else { continue };
            let result = if expired { "expired" } else { ap.mark.as_str() };
            let said = ap.case.as_deref().filter(|c| !c.is_empty()).unwrap_or(&ap.summary);
            self.engine.store.finish_attempt(id, result, ap.cost, &short(said, 500))?;
            ap.attempt_id = None;
        }
        Ok(())
    }

    // ───────────────────────── the council ─────────────────────────

    /// The council decides after the retries or the spend cap. False when the run ends: the order is parked, or a lab task
    /// that a request made is let go (§4.8).
    pub(crate) fn council_cap(&self, job: &Job, failure: &Failure) -> Flow<bool> {
        let (oid, tid) = (job.oid(), job.tid());
        let state = self.engine.state(oid, tid)?;
        let optional = self.engine.optional(oid, tid)?;
        if state.councils >= MAX_COUNCILS_PER_RUN && optional {
            let argument = format!("It went to the council {} times in one run.", state.councils);
            self.engine.apply_council(oid, tid, &json!({"choice": "the fallback", "argument": argument}))?;
            return Ok(false);
        }
        if state.councils >= MAX_COUNCILS_PER_RUN {
            let note = format!("{tid} went to the council {} times in one run. The order is parked until a person looks at it.",
                               state.councils);
            self.engine.set_order_status(oid, OrderStatus::Parked, &note)?;
            self.let_go(job, PARKED);
            return Ok(false);
        }
        let question = format!("{tid} failed its test {} times or reached its spend cap. What now?", failure.n);
        let extra = Extra { report: &failure.report, note: &failure.case, choices: true, optional };
        let decision = self.ask_council(job, &question, &COUNCIL_CAP_OPTIONS.map(String::from), extra)?;
        self.engine.apply_council(oid, tid, &decision)?;
        if self.parked(job)? {
            self.let_go(job, PARKED);
            return Ok(false);
        }
        Ok(self.engine.state(oid, tid)?.lease.as_deref() == Some(job.loop_id()))      // a lab task that was let go has none
    }

    /// Puts a question to the council. What it costs counts toward the totals, not toward the task's cap.
    pub(crate) fn ask_council(&self, job: &Job, question: &str, options: &[String], extra: Extra) -> Flow<Value> {
        job.run.beat(Some(Step::Council), None)?;
        let context = self.context(job, extra)?;
        let decision = self.council.decide(&Question {
            order_id: job.oid(), task_id: job.tid(), question, options, context: &context,
            seats: &job.settings.council, settings: &job.settings, cancel: Some(job.run.cancel.clone()),
        })?;
        self.engine.add_spend(job.oid(), job.tid(), decision["cost_usd"].as_f64().unwrap_or(0.0), false)?;
        Ok(decision)
    }

    /// The council could not decide: the engine is told, and the task is let go when that parked the order.
    pub(crate) fn undecided(&self, job: &Job, decision: &Value) -> Flow<()> {
        self.engine.apply_council(job.oid(), job.tid(), decision)?;
        if self.parked(job)? {
            self.let_go(job, "The council could not decide.");
        }
        Ok(())
    }

    pub(crate) fn parked(&self, job: &Job) -> Flow<bool> {
        Ok(self.engine.store.get_order(job.oid())?.is_some_and(|row| row.status == OrderStatus::Parked))
    }

    pub(crate) fn let_go(&self, job: &Job, reason: &str) {
        let _ = self.engine.release(job.oid(), job.tid(), job.loop_id(), reason);     // the lease may be gone already
    }

    /// The CONTEXT part of a council question: the task card, what broke each try, decisions, spend, the report.
    pub(crate) fn context(&self, job: &Job, extra: Extra) -> Flow<String> {
        let (oid, tid) = (job.oid(), job.tid());
        let st = self.engine.state(oid, tid)?;
        let runner_up = if extra.choices { self.engine.runner_up(oid, tid)? } else { None };
        Ok(prompts::council_context(&CouncilContext {
            cases: &self.cases(job)?, decisions: &self.engine.decisions(oid, tid)?, report: extra.report, spent: Some(st.spent_usd),
            cap: Some(st.cap_usd), tries: Some(st.tries), note: extra.note, choices: extra.choices, optional: extra.optional,
            stage_line: &self.stage_line(job)?, runner_up: runner_up.as_ref(), blueprint_raw: Some(&self.blueprint().raw),
            ..CouncilContext::new(&job.task, &job.order)
        }))
    }

    /// Its stage has spent $x of its $y cap, when the stage has a cap. "" otherwise.
    fn stage_line(&self, job: &Job) -> Flow<String> {
        let money = self.engine.stage_money(job.oid())?.get(&job.task.stage).copied().unwrap_or_default();
        Ok(money.cap.map(|cap| format!("Its stage has spent ${:.2} of its ${cap:.2} cap.", money.spent)).unwrap_or_default())
    }

    // ───────────────────────── agents ─────────────────────────

    /// What a maker's backend calls with each line of its agent.
    pub(crate) fn emitter<'a>(&'a self, job: &'a Job, index: usize) -> Emitter<'a> {
        Emitter { engine: &self.engine, job, index, last: Mutex::new((None, None)) }
    }

    /// What a checker's or a red team's backend calls with each line. Their work is secret, so only a line that says the
    /// agent waits for memory goes to the log.
    pub(crate) fn only_waits<'a>(&'a self, job: &'a Job) -> impl Fn(&str) + Sync + 'a {
        move |line| {
            if line.ends_with(WAITS) {
                note_wait(&self.engine, job, line);
            }
        }
    }

    /// Books what an agent's call cost, and says in the log when programs of it were stopped for memory.
    pub(crate) fn book(&self, job: &Job, result: &AgentResult) -> Flow<()> {
        self.engine.add_spend(job.oid(), job.tid(), result.cost_usd, true)?;
        if result.memory_kills == 0 {
            return Ok(());
        }
        let limit = match job.machine["agent_memory_gb"].as_f64() {
            Some(gb) => format!("the {gb:.1} GB of memory one agent may use"),
            None => "the memory there is".into(),
        };
        let (programs, were) = if result.memory_kills == 1 { ("One program".to_string(), "was") }
                               else { (format!("{} programs", result.memory_kills), "were") };
        let text = format!("{programs} of an agent of {} used more than {limit} and {were} stopped.", job.tid());
        self.engine.log(job.oid(), "memory", &text, Some(job.tid()), Some(job.loop_id()))?;
        let mut notes = job.memory_notes.lock();
        let advice = format!("{programs} of an earlier agent used more than {limit} and {were} stopped. Use less at once: smaller \
                              batches, fewer copies, one process at a time.");
        if !notes.contains(&advice) {
            notes.push(advice);
        }
        Ok(())
    }
}

enum Ready {
    Made(Tests, Vec<Approach>),
    Ended(Outcome),
}

/// The text on one line, cut to `limit` characters.
pub(crate) fn short(text: &str, limit: usize) -> String {
    py::one_line(text, limit)
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    let said = panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
    format!("a fault in the factory itself: {}", said.unwrap_or_else(|| "no text".into()))
}
