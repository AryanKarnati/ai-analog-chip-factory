use super::*;
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{Event, OrderStatus, Settings, Status};
use factory_core::presets::settings_preset;
use factory_core::store::Store;
use factory_core::tools::ToolRegistry;
use factory_guard::{Kind, Limits, MB, Place};
use parking_lot::Mutex as Lock;
use serde_json::json;

const EMPTY_ANSWER: fn() -> Value = || {
    json!({"summary": "made", "numbers": [], "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [],
           "decision_needed": null})
};

/// Stands in for the task loop: posts an empty answer for the task it was given (seal-tests seals two made-up items).
struct PostingTaskLoop {
    engine: Arc<Engine>,
    calls: Lock<Vec<(String, String, String)>>,
    fail_first: usize,
}

impl PostingTaskLoop {
    fn new(engine: &Arc<Engine>, fail_first: usize) -> Arc<PostingTaskLoop> {
        Arc::new(PostingTaskLoop { engine: engine.clone(), calls: Lock::new(Vec::new()), fail_first })
    }
    fn called(&self) -> Vec<(String, String, String)> {
        self.calls.lock().clone()
    }
}

impl Work for PostingTaskLoop {
    fn run(&self, order_id: &str, task_id: &str, loop_id: &str) {
        let failing = {
            let mut calls = self.calls.lock();
            calls.push((order_id.into(), task_id.into(), loop_id.into()));
            calls.len() <= self.fail_first
        };
        if failing {
            panic!("the fake maker fell over");
        }
        let st = self.engine.state(order_id, task_id).unwrap();
        let mut answer = EMPTY_ANSWER();
        let mut folder = None;
        if self.engine.task_def(order_id, task_id).unwrap().has_tool("seal-tests") {
            let dir = self.engine.runs_dir.join("fake-maker");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("items.json"), r#"["one", "two"]"#).unwrap();
            answer["seal"] = json!([{"file": "items.json"}]);
            folder = Some(dir);
        }
        self.engine.post(order_id, task_id, loop_id, None, &answer, &st.claim_inputs, folder.as_deref(), false).unwrap();
    }
}

/// A task loop whose task only ends when cancel_all is called, like an agent that is still running.
struct BlockingTaskLoop {
    entered: Signal,
    cancelled: Signal,
}

impl Work for BlockingTaskLoop {
    fn run(&self, _: &str, _: &str, _: &str) {
        self.entered.set();
        self.cancelled.wait(30.0);
    }
    fn cancel_all(&self) {
        self.cancelled.set();
    }
}

/// A work that does nothing and has no cancel_all of its own.
struct IdleWork;
impl Work for IdleWork {
    fn run(&self, _: &str, _: &str, _: &str) {}
}

struct Setup {
    _dir: tempfile::TempDir,
    engine: Arc<Engine>,
    store: Arc<Store>,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let bp = Arc::new(Blueprint::load(None).unwrap());
    let store = Arc::new(Store::open(&dir.path().join("loops.sqlite")).unwrap());
    let runs = dir.path().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let tools = Arc::new(ToolRegistry::new(&bp, None, &runs));
    let engine = Arc::new(Engine::new(store.clone(), bp, &runs, Some(Settings::default()), tools).unwrap());
    Setup { _dir: dir, engine, store }
}

fn wait_for(mut predicate: impl FnMut() -> bool, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    predicate()
}

fn finished(engine: &Engine, oid: &str) -> bool {
    engine.snapshot(oid, 1 << 62).map(|snap| snap["finished"].as_bool().unwrap_or(false)).unwrap_or(false)
}

/// The test plays the person: signs every person task the moment it waits.
fn sign_everything_waiting(engine: Arc<Engine>, oid: String, stop: Arc<Signal>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.is_set() {
            if let Ok(snap) = engine.snapshot(&oid, 1 << 62) {
                for w in snap["waiting"].as_array().into_iter().flatten() {
                    if w["kind"] == "sign" {
                        if let Some(task) = w["task"].as_str() {
                            let _ = engine.sign(&oid, task, "test", "", None, None);
                        }
                    }
                }
            }
            stop.wait(0.02);
        }
    })
}

fn stopped_signal() -> Arc<Signal> {
    Arc::new(Signal::new())
}

#[test]
fn test_pool_drives_an_order_to_the_finish() {
    let s = setup();
    let engine = &s.engine;
    let oid = engine.place_order(&json!({"name": "Loop order", "model": "tiny"})).unwrap();
    let work = PostingTaskLoop::new(engine, 0);
    let pool = LoopPool::new(engine.clone(), Guard::off(), work.clone(), 3);
    let sup = Supervisor::new(engine.clone(), Duration::from_millis(50));
    let stop = stopped_signal();
    let signer = sign_everything_waiting(engine.clone(), oid.clone(), stop.clone());
    pool.start();
    sup.start();
    let done = wait_for(|| finished(engine, &oid), Duration::from_secs(120)); // a debug build takes ~20 s
    stop.set();
    let _ = signer.join();
    sup.stop(Duration::from_secs(2));
    pool.stop(Duration::from_secs(10));
    assert!(done, "order did not finish");

    let calls = work.called();
    let tasks: Vec<&str> = calls.iter().map(|c| c.1.as_str()).collect();
    assert!(tasks.contains(&"trace-ops") && tasks.contains(&"define-evals"));
    assert!(!tasks.contains(&"sign-access") && !tasks.contains(&"sign-tapeout"));
    assert!(calls.iter().all(|c| ["loop-01", "loop-02", "loop-03"].contains(&c.2.as_str())));
    assert_eq!(s.store.get_order(&oid).unwrap().unwrap().status, OrderStatus::Finished);
}

#[test]
fn test_status_and_resize() {
    let s = setup();
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), PostingTaskLoop::new(&s.engine, 0), 2);
    assert!(pool.status().is_empty());
    pool.start();
    let ids = |pool: &LoopPool| -> Vec<String> {
        pool.status().iter().map(|s| s["loop"].as_str().unwrap_or_default().to_string()).collect()
    };
    let check = |pool: &LoopPool| {
        for s in pool.status() {
            let mut keys: Vec<&str> = s.as_object().unwrap().keys().map(|k| k.as_str()).collect();
            keys.sort();
            assert_eq!(keys, ["alive", "loop", "order", "since", "task"]);
        }
    };
    assert_eq!(ids(&pool), ["loop-01", "loop-02"]);
    assert!(pool.status().iter().all(|s| s["alive"] == true));
    check(&pool);

    pool.resize(4);
    assert_eq!(ids(&pool), ["loop-01", "loop-02", "loop-03", "loop-04"]);

    pool.resize(1);
    assert_eq!(ids(&pool), ["loop-01"]);

    pool.stop(Duration::from_secs(5));
    assert!(pool.status().is_empty());
}

#[test]
fn test_a_loop_that_raises_keeps_running_and_the_task_is_freed() {
    let s = setup();
    let engine = &s.engine;
    let oid = engine.place_order(&json!({"name": "Flaky order", "model": "tiny"})).unwrap();
    engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let work = PostingTaskLoop::new(engine, 1);
    let pool = LoopPool::new(engine.clone(), Guard::off(), work.clone(), 1);
    let sup = Supervisor::new(engine.clone(), Duration::from_millis(50));
    let stop = stopped_signal();
    let signer = sign_everything_waiting(engine.clone(), oid.clone(), stop.clone());
    pool.start();
    sup.start();
    let done = wait_for(|| finished(engine, &oid), Duration::from_secs(120));
    let alive = pool.status().iter().all(|s| s["alive"] == true);
    let errors: Vec<Event> = s.store.events(&oid, 0, 500, false).unwrap().into_iter().filter(|e| e.kind == "error").collect();
    stop.set();
    let _ = signer.join();
    sup.stop(Duration::from_secs(2));
    pool.stop(Duration::from_secs(10));
    assert!(done, "order did not finish");
    assert!(work.called().len() > 1);
    assert!(alive);
    assert!(errors.first().is_some_and(|e| e.message.contains("fake maker fell over")));
}

#[test]
fn test_paused_order_is_not_claimed() {
    let s = setup();
    let oid = s.engine.place_order(&json!({"name": "Paused order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&oid, OrderStatus::Paused, "").unwrap();
    let work = PostingTaskLoop::new(&s.engine, 0);
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), 2);
    pool.start();
    std::thread::sleep(Duration::from_millis(500));
    pool.stop(Duration::from_secs(5));
    assert!(work.called().is_empty());
}

#[test]
fn test_supervisor_expires_a_lease() {
    let s = setup();
    let engine = &s.engine;
    let oid = engine.place_order(&json!({"name": "Lease order", "model": "tiny"})).unwrap();
    engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let task = engine.claim(&oid, "loop-09").unwrap().expect("a task");
    let mut st = engine.state(&oid, &task).unwrap();
    st.lease_expires = Some(now() - 1.0); // the lease ran out
    s.store.save_state(&st).unwrap();

    let sup = Supervisor::new(engine.clone(), Duration::from_millis(50));
    sup.start();
    let freed = wait_for(|| engine.state(&oid, &task).unwrap().lease.is_none(), Duration::from_secs(20));
    sup.stop(Duration::from_secs(5));
    assert!(freed);
    assert_eq!(engine.state(&oid, &task).unwrap().status, Status::Ready);
    assert!(s.store.events(&oid, 0, 500, false).unwrap().iter().any(|e| e.kind == "lease"));
}

#[test]
fn test_supervisor_tick_refreshes_open_orders() {
    let s = setup();
    let oid = s.engine.place_order(&json!({"name": "Tick order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&oid, OrderStatus::Paused, "").unwrap();
    let sup = Supervisor::new(s.engine.clone(), Duration::from_secs(1));
    sup.tick(); // must not panic for a paused order
    assert_eq!(s.engine.open_orders().unwrap(), [oid]);
}

#[test]
fn test_stop_cancels_the_task_in_flight_before_joining() {
    let s = setup();
    let oid = s.engine.place_order(&json!({"name": "Long order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let work = Arc::new(BlockingTaskLoop { entered: Signal::new(), cancelled: Signal::new() });
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), 1);
    pool.start();
    assert!(work.entered.wait(10.0), "the loop never picked up a task");
    let t0 = Instant::now();
    pool.stop(Duration::from_secs(10));
    let elapsed = t0.elapsed();
    assert!(work.cancelled.is_set());
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert!(pool.status().is_empty());
}

#[test]
fn test_stop_works_when_the_task_loop_has_no_cancel_all() {
    let s = setup();
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), Arc::new(IdleWork), 2);
    pool.start();
    pool.stop(Duration::from_secs(5));
    assert!(pool.status().is_empty());
}

/// A guard whose one job holds all its memory, so that the next job has to wait.
fn guard_with_a_waiting_job() -> (Arc<Guard>, Option<factory_guard::Job>, Arc<Signal>, JoinHandle<()>) {
    let guard = Guard::new(Limits { total: MB, per_job: MB }, Place::Watch);
    let holder = guard.start(Kind::Agent, "holder", None, None);
    let cancel = Arc::new(Signal::new());
    let (g, c) = (guard.clone(), cancel.clone());
    let waiter = std::thread::spawn(move || {
        let _ = g.start(Kind::Agent, "waiter", Some(&c), None);
    });
    (guard, holder, cancel, waiter)
}

#[test]
fn test_a_live_order_waits_while_a_job_waits_for_memory() {
    let s = setup();
    let engine = &s.engine;
    let dry = engine.place_order(&json!({"name": "Dry order", "model": "tiny"})).unwrap();
    engine.update_settings(&settings_preset("live").unwrap()).unwrap();
    let live = engine.place_order(&json!({"name": "Live order", "model": "tiny"})).unwrap();
    assert!(engine.order_settings(&live).unwrap().live());
    assert!(!engine.order_settings(&dry).unwrap().live());
    engine.set_order_status(&dry, OrderStatus::Running, "").unwrap();
    engine.set_order_status(&live, OrderStatus::Running, "").unwrap();

    let (guard, holder, cancel, waiter) = guard_with_a_waiting_job();
    assert!(wait_for(|| guard.waiting() == 1, Duration::from_secs(10)));

    let work = PostingTaskLoop::new(engine, 0);
    let pool = LoopPool::new(engine.clone(), guard.clone(), work.clone(), 2);
    pool.start();
    let dry_ran = wait_for(|| !work.called().is_empty(), Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(300));
    let before_release: Vec<(String, String, String)> = work.called();
    assert!(dry_ran, "the dry order did not run while the live one waited");
    assert!(before_release.iter().all(|c| c.0 == dry), "a live task was taken while a job waited");

    cancel.set();
    let _ = waiter.join();
    assert!(wait_for(|| guard.waiting() == 0, Duration::from_secs(10)));
    let live_ran = wait_for(|| work.called().iter().any(|c| c.0 == live), Duration::from_secs(10));
    pool.stop(Duration::from_secs(10));
    drop(holder);
    assert!(live_ran, "the live order did not go on when the wait ended");
}
