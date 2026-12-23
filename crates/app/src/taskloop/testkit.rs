//! What the task loop's tests share: a real store, engine and tool registry in a temp folder, dry-run agents that a test can
//! answer for, a council that always says the same, and ways to drive an order. No model call, no network.
#![allow(dead_code)]

use super::{Flow, Job, Run, TaskLoop};
use factory_agents::backends::dryrun::DryRunBackend;
use factory_agents::council::{Decide, Question};
use factory_agents::foundry::{Foundry, FoundryAnswer, FoundryFactory};
use factory_agents::machine::Machine;
use factory_core::Result;
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{AgentBackend, AgentCall, AgentResult, Event, OrderStatus, Settings, Status};
use factory_core::store::{Find, Store};
use factory_core::tools::ToolRegistry;
use factory_core::util::now;
use factory_engine::Engine;
use factory_guard::Guard;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const LOOP: &str = "loop-01";

pub struct Env {
    pub eng: Arc<Engine>,
    pub tools: Arc<ToolRegistry>,
    pub runs: PathBuf,
    pub settings: Settings,
    pub dir: tempfile::TempDir,
}
impl Env {
    pub fn store(&self) -> &Store {
        &self.eng.store
    }
    pub fn sim(&self) -> Value {
        self.eng.blueprint.sim().clone()
    }
}

pub fn env() -> Env {
    env_with(|_| {}, |_| {})
}
/// `change` gets the settings, `simulate` the blueprint's `sim` part (for example sim["fail"]["outside"]).
pub fn env_with(change: impl FnOnce(&mut Settings), simulate: impl FnOnce(&mut Value)) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = Blueprint::load(None).unwrap().raw;
    simulate(&mut raw["sim"]);
    let bp = Arc::new(Blueprint::new(raw).unwrap());
    let store = Arc::new(Store::open(&dir.path().join("f.sqlite")).unwrap());
    let mut settings = Settings { dryrun_speed: 0.001, approaches: 1, max_tries: 3, heartbeat_s: 0.05, dryrun_request_rate: 0.0,
                                  ..Settings::default() };
    change(&mut settings);
    let runs = dir.path().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let tools = Arc::new(ToolRegistry::new(&bp, None, &runs));
    let eng = Arc::new(Engine::new(store, bp, &runs, Some(settings.clone()), tools.clone()).unwrap());
    Env { eng, tools, runs, settings, dir }
}

pub fn new_order(env: &Env) -> String {
    env.eng.place_order(&json!({"model": "tiny test model", "name": "Loop test"})).unwrap()
}
pub fn events_of(env: &Env, oid: &str) -> Vec<Event> {
    env.store().events(oid, 0, 1_000_000, false).unwrap()
}
pub fn answer(value: i64) -> Value {
    json!({"summary": "scripted answer", "numbers": [{"name": "dryrun_ok", "value": value}], "artifacts": [], "library": [],
           "requests": [], "tools": [], "journal": [], "decision_needed": null})
}
pub fn answered(data: Value) -> AgentResult {
    AgentResult { ok: true, data: Some(data), ..AgentResult::default() }
}
/// A maker answer whose number fails the dry-run test.
pub fn wrong() -> AgentResult {
    answered(answer(0))
}
/// A red team's verdict.
pub fn verdict(passed: bool, case: &str) -> AgentResult {
    answered(json!({"pass": passed, "findings": ["checked"], "case": case}))
}

/// Answers a call itself (Some) or lets the dry-run agent do it (None).
pub type Hook = Box<dyn Fn(&AgentCall) -> Option<AgentResult> + Send + Sync>;

/// Dry-run agents with hooks. `calls` holds every call.
pub struct Scripted {
    dry: DryRunBackend,
    maker: Option<Hook>,
    checker: Option<Hook>,
    pub calls: Mutex<Vec<AgentCall>>,
}
impl Scripted {
    pub fn new(env: &Env) -> Scripted {
        Scripted::with_sim(env, env.sim())
    }
    pub fn with_sim(env: &Env, sim: Value) -> Scripted {
        Scripted { dry: DryRunBackend::new(&env.settings.maker, &env.settings, Some(sim)), maker: None, checker: None,
                   calls: Mutex::default() }
    }
    pub fn maker(mut self, hook: impl Fn(&AgentCall) -> Option<AgentResult> + Send + Sync + 'static) -> Scripted {
        self.maker = Some(Box::new(hook));
        self
    }
    /// Checker calls only: a red team call goes to the dry-run agent unless `everyone` is used.
    pub fn checker(mut self, hook: impl Fn(&AgentCall) -> Option<AgentResult> + Send + Sync + 'static) -> Scripted {
        self.checker = Some(Box::new(hook));
        self
    }
    pub fn role_calls(&self, role: &str) -> Vec<AgentCall> {
        self.calls.lock().iter().filter(|c| c.role == role).cloned().collect()
    }
}
impl AgentBackend for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn family(&self) -> &str {
        "dryrun"
    }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        self.calls.lock().push(call.clone());
        let hook = match call.role.as_str() {
            "maker" => &self.maker,
            "checker" => &self.checker,
            _ => &None,
        };
        hook.as_ref().and_then(|h| h(call)).unwrap_or_else(|| self.dry.run(call, on_event))
    }
}

/// Always chooses the same option; `asked` holds what it was asked.
pub struct FakeCouncil {
    pub choice: Option<String>,
    pub argument: String,
    pub reopen: Vec<String>,
    pub asked: Mutex<Vec<Asked>>,
}
#[derive(Debug, Clone)]
pub struct Asked {
    pub question: String,
    pub options: Vec<String>,
    pub context: String,
}
pub fn council(choice: &str) -> Arc<FakeCouncil> {
    council_that(Some(choice), &[])
}
/// None: the council cannot decide. reopen: the tasks its vote names.
pub fn council_that(choice: Option<&str>, reopen: &[&str]) -> Arc<FakeCouncil> {
    Arc::new(FakeCouncil { choice: choice.map(Into::into), argument: "Try again with more budget.".into(),
                           reopen: reopen.iter().map(|r| r.to_string()).collect(), asked: Mutex::default() })
}
impl Decide for FakeCouncil {
    fn decide(&self, q: &Question) -> Result<Value> {
        self.asked.lock().push(Asked { question: q.question.into(), options: q.options.to_vec(), context: q.context.into() });
        Ok(json!({"question": q.question, "choice": self.choice, "argument": self.argument, "reopen": self.reopen, "cost_usd": 0.0}))
    }
}

/// A task loop with these agents and a council that says "more budget".
pub fn loop_for(env: &Env, agents: &Arc<Scripted>) -> TaskLoop {
    loop_with(env, agents, council("more budget"))
}
pub fn loop_with(env: &Env, agents: &Arc<Scripted>, council: Arc<dyn Decide>) -> TaskLoop {
    let agents: Arc<dyn AgentBackend> = agents.clone();
    TaskLoop::new(env.eng.clone(), env.tools.clone(), &env.runs, Guard::off(), Machine::here(),
                  Arc::new(move |_, _| Ok(agents.clone())))
        .with_council(council)
}

/// A job for one task without a lease, for tests that call one step of the loop: its heartbeats do nothing.
pub fn job_for(tl: &TaskLoop, oid: &str, tid: &str) -> Job {
    let task = tl.engine.task_def(oid, tid).unwrap();
    ok(tl.job(&Run::new(None, oid, tid, LOOP), task))
}
/// The value of a step that must not halt.
pub fn ok<T>(step: Flow<T>) -> T {
    step.unwrap_or_else(|halt| panic!("the step halted: {halt:?}"))
}

/// The folder of try n (its name carries a token per claim, DESIGN §5.4). place: "tasks" or "checker".
pub fn try_dir(env: &Env, oid: &str, tid: &str, n: i64, place: &str) -> PathBuf {
    let start = format!("try-{n}-");
    let found: Vec<PathBuf> = std::fs::read_dir(env.runs.join(oid).join(place).join(tid)).unwrap()
        .map(|e| e.unwrap().path()).filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&start)).collect();
    assert_eq!(found.len(), 1, "one folder for try {n}: {found:?}");
    found.into_iter().next().unwrap()
}

pub fn claim_and_run(env: &Env, oid: &str, tl: &TaskLoop) -> String {
    let tid = env.eng.claim(oid, LOOP).unwrap().expect("a task is ready");
    tl.run(oid, &tid, LOOP);
    tid
}
/// Signs every person task that waits for a signature. True if there was one.
pub fn sign_waiting(env: &Env, oid: &str) -> bool {
    let snap = env.eng.snapshot(oid, 0).unwrap();
    let waiting: Vec<&str> = snap["waiting"].as_array().unwrap().iter().filter(|w| w["kind"] == "sign")
        .map(|w| w["task"].as_str().unwrap()).collect();
    for tid in &waiting {
        env.eng.sign(oid, tid, "tester", "", None, None).unwrap();
    }
    !waiting.is_empty()
}
/// A stand-in for the loop pool: claim, run, sign. Stops when `until` is true or nothing moves.
pub fn drive(env: &Env, oid: &str, tl: &TaskLoop, until: impl Fn() -> bool, limit: usize) -> bool {
    for _ in 0..limit {
        if until() {
            return true;
        }
        match env.eng.claim(oid, LOOP).unwrap() {
            Some(tid) => tl.run(oid, &tid, LOOP),
            None if sign_waiting(env, oid) => {}
            None => break,
        }
    }
    until()
}

/// Puts this task on the loop's lease, whatever else is ready, and runs it.
pub fn run_task(env: &Env, oid: &str, tl: &TaskLoop, tid: &str) {
    take(env, oid, tid);
    tl.run(oid, tid, LOOP);
}
/// Puts this task on the loop's lease and gives back every other one claimed on the way.
pub fn take(env: &Env, oid: &str, tid: &str) {
    let mut others = Vec::new();
    loop {
        let got = env.eng.claim(oid, LOOP).unwrap().unwrap_or_else(|| panic!("{tid} is not ready"));
        if got == tid {
            break;
        }
        others.push(got);
    }
    for other in others {
        env.eng.release(oid, &other, LOOP, "not now").unwrap();
    }
}
/// Puts a task that has no upstream (so nothing can make it ready) on the loop's lease, as a claim would.
pub fn claim_by_hand(env: &Env, oid: &str, tid: &str) {
    let mut st = env.store().get_state(oid, tid).unwrap();
    (st.status, st.lease, st.lease_expires) = (Status::Active, Some(LOOP.into()), Some(now() + 60.0));
    env.store().save_state(&st).unwrap();
}
/// The task posts another number, so what stands on it goes stale.
pub fn move_number(env: &Env, oid: &str, tid: &str, value: i64) {
    let mut st = env.store().get_state(oid, tid).unwrap();
    (st.status, st.lease, st.lease_expires) = (Status::Active, Some(LOOP.into()), Some(now() + 60.0));
    env.store().save_state(&st).unwrap();
    let mut ans = answer(1);
    ans["numbers"] = json!([{"name": "moved", "value": value, "page": "orders"}]);
    env.eng.post(oid, tid, LOOP, None, &ans, &st.inputs, None, false).unwrap();
}
/// trace-ops and fold-weights, which stands on it, have posted; then trace-ops moved. keep: how often the dry-run checker
/// finds that an earlier result still holds. `hooks` may add hooks to the agents.
pub fn rerun_env(keep: f64, hooks: impl FnOnce(Scripted) -> Scripted) -> (Env, String, Arc<Scripted>, TaskLoop) {
    let env = env();
    let oid = new_order(&env);
    let mut sim = env.sim();
    sim["staleKeep"] = json!(keep);
    sim["fail"] = json!({});
    let agents = Arc::new(hooks(Scripted::with_sim(&env, sim)));
    let tl = loop_for(&env, &agents);
    run_task(&env, &oid, &tl, "trace-ops");
    run_task(&env, &oid, &tl, "fold-weights");
    assert_eq!(status(&env, &oid, "fold-weights"), Status::Done);
    move_number(&env, &oid, "trace-ops", 5);
    assert_eq!(status(&env, &oid, "fold-weights"), Status::Ready);
    (env, oid, agents, tl)
}
/// Posts every task before `last` straight through the engine, without agents and tests, and signs what waits.
pub fn fast_forward(env: &Env, oid: &str, last: &str) {
    let folder = env.runs.join("fake-maker");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("items.json"), r#"["one", "two"]"#).unwrap();
    loop {
        let Some(tid) = env.eng.claim(oid, LOOP).unwrap() else {
            assert!(sign_waiting(env, oid), "nothing moves before {last}");
            continue;
        };
        if tid == last {
            break;
        }
        let mut ans = answer(1);
        if env.eng.task_def(oid, &tid).unwrap().has_tool("seal-tests") {
            ans["seal"] = json!([{"file": "items.json"}]);
        }
        env.eng.post(oid, &tid, LOOP, None, &ans, &env.eng.state(oid, &tid).unwrap().claim_inputs, Some(&folder), false).unwrap();
    }
    env.eng.release(oid, last, LOOP, "not now").unwrap();
}

pub fn status(env: &Env, oid: &str, tid: &str) -> Status {
    env.eng.state(oid, tid).unwrap().status
}
pub fn order_status(env: &Env, oid: &str) -> OrderStatus {
    env.store().get_order(oid).unwrap().unwrap().status
}
/// (role, outcome) of every attempt of the task, oldest first.
pub fn outcomes(env: &Env, oid: &str, tid: &str) -> Vec<(String, String)> {
    env.store().attempts(oid, Some(tid)).unwrap().into_iter().map(|a| (a.role, a.outcome)).collect()
}
/// The journal entries of a task: their values.
pub fn journal_of(env: &Env, oid: &str, tid: &str) -> Vec<Value> {
    let prefix = format!("{tid}/");
    env.store().entries(oid, "journal", Find { prefix: Some(&prefix), ..Find::default() }).unwrap()
        .into_iter().map(|e| e.value).collect()
}

/// Turns the first bundle away, then accepts. `bundles` holds the folders it was given.
#[derive(Default)]
pub struct RejectOnce {
    pub bundles: Mutex<Vec<PathBuf>>,
}
struct Shared(Arc<RejectOnce>);
impl Foundry for Shared {
    fn name(&self) -> &str {
        "reject-once"
    }
    fn submit(&self, _order_id: &str, bundle_dir: &Path, attempt: i64) -> Result<FoundryAnswer> {
        self.0.bundles.lock().push(bundle_dir.to_path_buf());
        let (status, report) = if attempt == 1 { ("rejected", "The seal ring is open.") } else { ("accepted", "All checks passed.") };
        Ok(FoundryAnswer { status: status.into(), report: report.into() })
    }
}
pub fn foundry_factory(foundry: &Arc<RejectOnce>) -> FoundryFactory {
    let foundry = foundry.clone();
    Arc::new(move |_, _, _| Ok(Box::new(Shared(foundry.clone()))))
}

/// A Claude Code transcript, one JSON line per event.
pub fn stream(events: &[Value]) -> String {
    events.iter().map(|e| format!("{e}\n")).collect()
}
pub fn tool_use(command: &str) -> Value {
    json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": command}}]}})
}
pub fn tool_result(text: &str) -> Value {
    json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": text}]}})
}
