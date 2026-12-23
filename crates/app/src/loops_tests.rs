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

/// A task loop that is cancelled only when the call comes while its task runs, as `TaskLoop` is. `at_start` is called when a
/// task starts.
#[derive(Default)]
struct LateTaskLoop {
    entered: Signal,
    going_on: Signal,
    running: Lock<Option<Arc<Signal>>>,
    ran: Lock<Vec<String>>,
}
impl Work for LateTaskLoop {
    fn run(&self, order_id: &str, _: &str, _: &str) {
        self.ran.lock().push(order_id.to_string());
        self.entered.set();
        self.going_on.wait(10.0);                    // the pool's first call comes in this gap
        let cancel = Arc::new(Signal::new());
        *self.running.lock() = Some(cancel.clone());
        cancel.wait(30.0);
    }
    fn cancel_all(&self) {
        if let Some(cancel) = &*self.running.lock() {
            cancel.set();
        }
        self.going_on.set();
    }
}

#[test]
fn a_task_that_was_taken_just_before_the_stop_is_cancelled_too() {
    let s = setup();
    let oid = s.engine.place_order(&json!({"name": "Late order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let work = Arc::new(LateTaskLoop::default());
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), 1);
    pool.start();
    assert!(work.entered.wait(10.0), "the loop never picked up a task");
    let t0 = Instant::now();
    pool.stop(Duration::from_secs(20));
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
}

/// A task loop that keeps its task until it is told to go on, and notes what the pool gave it.
struct HoldingTaskLoop {
    go_on: Arc<Signal>,
    calls: Lock<Vec<(String, String)>>,
}
impl Work for HoldingTaskLoop {
    fn run(&self, order_id: &str, _: &str, loop_id: &str) {
        self.calls.lock().push((order_id.into(), loop_id.into()));
        self.go_on.wait(30.0);
    }
    fn cancel_all(&self) {
        self.go_on.set();
    }
}

fn holding(s: &Setup, orders: usize, size: i64) -> (Vec<String>, Arc<HoldingTaskLoop>, Arc<LoopPool>) {
    let ids: Vec<String> = (0..orders).map(|_| {
        let oid = s.engine.place_order(&json!({"name": "Held order", "model": "tiny"})).unwrap();
        s.engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
        oid
    }).collect();
    let work = Arc::new(HoldingTaskLoop { go_on: Arc::new(Signal::new()), calls: Lock::new(Vec::new()) });
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), size);
    pool.start();
    (ids, work, pool)
}

#[test]
fn the_loops_take_tasks_from_every_running_order_in_turn() {
    let s = setup();
    let (ids, work, pool) = holding(&s, 2, 4);
    assert!(wait_for(|| work.calls.lock().len() == 4, Duration::from_secs(20)));
    let served: Vec<String> = work.calls.lock().iter().map(|c| c.0.clone()).collect();
    pool.stop(Duration::from_secs(10));
    for id in &ids {
        assert_eq!(served.iter().filter(|o| *o == id).count(), 2, "{served:?}");
    }
}

#[test]
fn the_status_names_the_task_only_while_the_loop_works_on_it() {
    let s = setup();
    let (ids, work, pool) = holding(&s, 1, 1);
    assert!(wait_for(|| work.calls.lock().len() == 1, Duration::from_secs(20)));
    assert_eq!(pool.status()[0]["order"], json!(ids[0]));
    assert!(pool.status()[0]["task"].is_string() && pool.status()[0]["since"].is_f64());
    s.engine.set_order_status(&ids[0], OrderStatus::Paused, "").unwrap();
    work.go_on.set();
    assert!(wait_for(|| pool.status()[0]["task"].is_null(), Duration::from_secs(20)));
    assert!(pool.status()[0]["order"].is_null() && pool.status()[0]["since"].is_null());
    pool.stop(Duration::from_secs(10));
}

#[test]
fn the_name_of_a_loop_that_still_works_is_not_given_to_a_new_one() {
    let s = setup();
    let (_, work, pool) = holding(&s, 1, 2);
    assert!(wait_for(|| work.calls.lock().len() == 2, Duration::from_secs(20)));
    pool.resize(1);                                  // loop-02 finishes its task first
    pool.resize(2);
    let names: Vec<Value> = pool.status().iter().map(|l| l["loop"].clone()).collect();
    assert_eq!(names, [json!("loop-01"), json!("loop-03")]);
    pool.stop(Duration::from_secs(10));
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
fn a_live_order_starts_no_task_while_the_disk_is_almost_full() {
    let s = setup();
    s.engine.update_settings(&settings_preset("live").unwrap()).unwrap();
    let live = s.engine.place_order(&json!({"name": "Live order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&live, OrderStatus::Running, "").unwrap();
    let mut pool = LoopPool::new(s.engine.clone(), Guard::off(), PostingTaskLoop::new(&s.engine, 0), 1);
    let disk = |floor| crate::disk::Disk::with_floor(&s.engine.runs_dir, floor);
    Arc::get_mut(&mut pool).unwrap().disk = disk(u64::MAX);
    assert!(pool.pick("loop-01").unwrap().is_none());
    Arc::get_mut(&mut pool).unwrap().disk = disk(0);
    assert_eq!(pool.pick("loop-01").unwrap().map(|(order, _)| order), Some(live));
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

/// A running order that waits for the agent service until `seconds` from now.
fn held_order(s: &Setup, seconds: f64) -> String {
    let oid = s.engine.place_order(&json!({"name": "Held order", "model": "tiny"})).unwrap();
    s.engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let task = s.engine.claim(&oid, "loop-99").unwrap().unwrap();
    s.engine.hold(&oid, &task, "loop-99", "The agent is away.", Some(now() + seconds)).unwrap();
    oid
}

#[test]
fn loops_with_nothing_to_do_leave_the_database_alone_until_it_changes() {
    let s = setup();
    held_order(&s, 600.0);
    let work = PostingTaskLoop::new(&s.engine, 0);
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), 4);
    pool.start();
    std::thread::sleep(Duration::from_millis(2500));
    let looks = pool.state.lock().rr;
    assert!((1..=8).contains(&looks), "4 loops looked {looks} times in 2.5 s");

    // another program starts a second order
    let second = s.engine.place_order(&json!({"name": "Second order", "model": "tiny"})).unwrap();
    let other = Store::open(&s._dir.path().join("loops.sqlite")).unwrap();
    let running = factory_core::store::OrderUpdate { status: Some(OrderStatus::Running), ..Default::default() };
    other.update_order(&second, running).unwrap();
    let taken = wait_for(|| work.called().iter().any(|c| c.0 == second), Duration::from_secs(10));
    pool.stop(Duration::from_secs(10));
    assert!(taken, "nobody took a task of the order that another program started");
}

#[test]
fn the_loops_go_on_by_themselves_when_a_hold_ends() {
    let s = setup();
    let oid = held_order(&s, 600.0);
    let work = PostingTaskLoop::new(&s.engine, 0);
    let pool = LoopPool::new(s.engine.clone(), Guard::off(), work.clone(), 1);
    pool.start();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(work.called().is_empty(), "a task was taken during the hold");
    s.engine.clear_hold(&oid).unwrap();              // as when its time is over: nothing is written
    let went_on = wait_for(|| !work.called().is_empty(), Duration::from_secs(10));
    pool.stop(Duration::from_secs(10));
    assert!(went_on, "the hold is over, and nobody went on");
}

#[test]
fn a_pool_for_one_order_leaves_the_others_alone() {
    let s = setup();
    let ids: Vec<String> = (0..2).map(|_| {
        let oid = s.engine.place_order(&json!({"name": "One of two", "model": "tiny"})).unwrap();
        s.engine.set_order_status(&oid, OrderStatus::Running, "").unwrap();
        oid
    }).collect();
    let work = PostingTaskLoop::new(&s.engine, 0);
    let pool = LoopPool::for_order(s.engine.clone(), Guard::off(), work.clone(), 2, &ids[1]);
    pool.start();
    assert!(wait_for(|| work.called().len() >= 6, Duration::from_secs(20)));
    pool.stop(Duration::from_secs(10));
    assert!(work.called().iter().all(|c| c.0 == ids[1]), "{:?}", work.called());
}
