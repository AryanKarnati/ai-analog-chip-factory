//! The loop pool (DESIGN.md §8.1): maker loops that take ready tasks from running orders, and the supervisor that expires
//! leases on open orders. Each loop is a thread; the work itself is `TaskLoop::run`.

use crate::disk::Disk;
use crate::taskloop::TaskLoop;
use factory_core::{Error, Result};
use factory_core::store::Stamp;
use factory_core::util::{Signal, note, now};
use factory_engine::Engine;
use factory_guard::Guard;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A loop with nothing to do looks again this often.
pub const IDLE: Duration = Duration::from_millis(200);
/// While nothing is written to the database, a pool that found nothing to do looks again this often. Some things come with time
/// alone, such as the end of a hold.
const LOOK_ANYWAY: Duration = Duration::from_secs(1);
/// How often the supervisor refreshes every open order.
pub const SUPERVISE: Duration = Duration::from_secs(1);
/// While the pool stops, the agents in flight are cancelled again this often.
const CANCEL_AGAIN: Duration = Duration::from_millis(100);
/// A loop error is printed at most once this often for the same text.
const REPORT_GAP: Duration = Duration::from_secs(60);

/// What a loop does with a task it took: the task loop, or something simpler in tests.
pub trait Work: Send + Sync {
    fn run(&self, order_id: &str, task_id: &str, loop_id: &str);
    /// Cancels every run in flight. Safe from any thread.
    fn cancel_all(&self) {}
}
impl Work for TaskLoop {
    fn run(&self, order_id: &str, task_id: &str, loop_id: &str) {
        TaskLoop::run(self, order_id, task_id, loop_id);
    }
    fn cancel_all(&self) {
        TaskLoop::cancel_all(self);
    }
}

/// `size` loops named loop-01, loop-02 … Each takes one ready task at a time from a running order.
pub struct LoopPool {
    engine: Arc<Engine>,
    guard: Arc<Guard>,
    work: Arc<dyn Work>,
    /// the one order to work on (`./run.sh run`); None: every running order
    only: Option<String>,
    pub disk: Disk,
    state: Mutex<PoolState>,
}

/// The loop pool's lock holds this. Loops that are stopped by `resize` stay in `retiring` until `stop`.
struct PoolState {
    size: usize,
    running: bool,
    loops: BTreeMap<String, Rec>,
    retiring: BTreeMap<String, Rec>,
    /// round-robin cursor over the running orders
    rr: usize,
    /// the last look at every running order that found nothing to do
    quiet: Option<Quiet>,
    /// when a loop error text was last printed
    reported: HashMap<String, Instant>,
}

/// How things stood when no running order had a task to take.
struct Quiet {
    stamp: Stamp,
    /// whether a job waited for memory, or the disk was almost full: live orders were passed over then
    waiting: bool,
    at: Instant,
}

/// One loop thread, as the pool sees it.
struct Rec {
    id: String,
    stop: Arc<Signal>,
    /// set when the thread ends, however it ends
    ended: Arc<Signal>,
    doing: Arc<Mutex<Option<Doing>>>,
    thread: Option<JoinHandle<()>>,
}

impl Rec {
    fn alive(&self) -> bool {
        !self.ended.is_set()
    }
}

/// The task a loop is working on, and since when.
struct Doing {
    order: String,
    task: String,
    since: f64,
}

/// Sets its signal when the thread it lives in ends.
struct Ended(Arc<Signal>);
impl Drop for Ended {
    fn drop(&mut self) {
        self.0.set();
    }
}

impl LoopPool {
    /// A pool that works on every running order.
    pub fn new(engine: Arc<Engine>, guard: Arc<Guard>, work: Arc<dyn Work>, size: i64) -> Arc<LoopPool> {
        LoopPool::made(engine, guard, work, size, None)
    }

    /// A pool that works on one order only, whatever else is running.
    pub fn for_order(engine: Arc<Engine>, guard: Arc<Guard>, work: Arc<dyn Work>, size: i64, order: &str) -> Arc<LoopPool> {
        LoopPool::made(engine, guard, work, size, Some(order.into()))
    }

    fn made(engine: Arc<Engine>, guard: Arc<Guard>, work: Arc<dyn Work>, size: i64, only: Option<String>) -> Arc<LoopPool> {
        let state = PoolState {
            size: size.max(0) as usize,
            running: false,
            loops: BTreeMap::new(),
            retiring: BTreeMap::new(),
            rr: 0,
            quiet: None,
            reported: HashMap::new(),
        };
        let disk = Disk::of(&engine.runs_dir);
        #[cfg(test)]
        disk.pretend(false);      // no test may depend on how full this computer is
        Arc::new(LoopPool { engine, guard, work, only, disk, state: Mutex::new(state) })
    }

    pub fn start(self: &Arc<Self>) {
        let mut st = self.state.lock();
        st.running = true;
        for _ in 0..st.size.saturating_sub(st.loops.len()) {
            if !self.spawn(&mut st) {
                break;
            }
        }
    }

    /// Cancels the agents in flight, asks every loop to stop, then waits up to `timeout` in total.
    pub fn stop(&self, timeout: Duration) {
        let everyone: Vec<Rec> = {
            let mut st = self.state.lock();
            st.running = false;
            let mut all: Vec<Rec> = std::mem::take(&mut st.loops).into_values().collect();
            all.extend(std::mem::take(&mut st.retiring).into_values());
            all
        };
        for rec in &everyone {
            rec.stop.set();
        }
        self.cancel_agents();
        let deadline = Instant::now() + timeout;
        for mut rec in everyone {
            let Some(handle) = rec.thread.take() else { continue };
            if handle.thread().id() == std::thread::current().id() {
                continue;
            }
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if rec.ended.wait(left.min(CANCEL_AGAIN).as_secs_f64()) {
                    let _ = handle.join();
                    break;
                }
                if left.is_zero() {
                    break;
                }
                self.cancel_agents();            // it may have taken a task just after the call before
            }
        }
    }

    fn cancel_agents(&self) {
        if catch_unwind(AssertUnwindSafe(|| self.work.cancel_all())).is_err() {
            note("could not cancel the agents in flight");
        }
    }

    /// Adds loops, or stops the highest-numbered ones (each finishes its current task first).
    pub fn resize(self: &Arc<Self>, n: i64) {
        let n = n.max(0) as usize;
        let mut st = self.state.lock();
        st.size = n;
        if !st.running {
            return;
        }
        while st.loops.len() < n {
            if !self.spawn(&mut st) {
                break;
            }
        }
        let extra = st.loops.len().saturating_sub(n);
        let retire: Vec<String> = st.loops.keys().rev().take(extra).cloned().collect();
        for id in retire {
            if let Some(rec) = st.loops.remove(&id) {
                rec.stop.set();
                st.retiring.insert(id, rec);
            }
        }
    }

    /// `[{"loop", "order", "task", "since", "alive"}, …]`, in the order of the loops' names.
    pub fn status(&self) -> Vec<Value> {
        let st = self.state.lock();
        st.loops
            .values()
            .map(|rec| {
                let doing = rec.doing.lock();
                let (order, task, since) = match &*doing {
                    Some(d) => (json!(d.order), json!(d.task), json!(d.since)),
                    None => (Value::Null, Value::Null, Value::Null),
                };
                json!({"loop": rec.id, "order": order, "task": task, "since": since, "alive": rec.alive()})
            })
            .collect()
    }

    /// Starts the lowest free loop-NN id. A retiring loop with the same id is not reused until its thread ends.
    /// False when the thread could not be started.
    fn spawn(self: &Arc<Self>, st: &mut PoolState) -> bool {
        let id = free_id(st);
        let stop = Arc::new(Signal::new());
        let ended = Arc::new(Signal::new());
        let doing = Arc::new(Mutex::new(None));
        let pool = self.clone();
        let (loop_id, t_stop, t_doing, t_ended) = (id.clone(), stop.clone(), doing.clone(), ended.clone());
        let spawned = std::thread::Builder::new().name(id.clone()).spawn(move || {
            let _ended = Ended(t_ended);
            pool.run_loop(&loop_id, &t_stop, &t_doing);
        });
        match spawned {
            Ok(thread) => {
                st.loops.insert(id.clone(), Rec { id, stop, ended, doing, thread: Some(thread) });
                true
            }
            Err(e) => {
                note(format!("{id} could not start: {e}"));
                false
            }
        }
    }

    fn run_loop(&self, id: &str, stop: &Signal, doing: &Mutex<Option<Doing>>) {
        while !stop.is_set() {
            // a panic must not end the loop: nothing would start it again
            let picked = catch_unwind(AssertUnwindSafe(|| self.pick(id)))
                .unwrap_or_else(|panic| Err(Error::other(panic_text(panic.as_ref()))));
            let (order, task) = match picked {
                Ok(Some(picked)) => picked,
                Ok(None) => {
                    stop.wait(IDLE.as_secs_f64());
                    continue;
                }
                Err(e) => {
                    self.report(&format!("{id} could not claim a task: {e}"));
                    stop.wait(IDLE.as_secs_f64());
                    continue;
                }
            };
            *doing.lock() = Some(Doing { order: order.clone(), task: task.clone(), since: now() });
            self.run_task(id, &order, &task);
            *doing.lock() = None;
        }
    }

    /// The next ready task, from the running orders in turn. A live order waits while a job waits for memory or the disk is
    /// almost full, so the other orders are tried instead. When there was nothing to do and nothing has been written since, nobody looks: an order
    /// can wait for days, and a look reads all of its tasks.
    fn pick(&self, loop_id: &str) -> Result<Option<(String, String)>> {
        let stamp = self.engine.store.stamp()?;      // before the look, so that a change during it counts
        let waiting = self.guard.waiting() > 0 || self.disk.low();
        let quiet = |q: &Quiet| q.stamp == stamp && q.waiting == waiting && q.at.elapsed() < LOOK_ANYWAY;
        if self.state.lock().quiet.as_ref().is_some_and(quiet) {
            return Ok(None);
        }
        let mut orders = self.engine.running_orders()?;
        orders.retain(|id| self.only.as_ref().is_none_or(|only| id == only));
        if orders.is_empty() {
            return Ok(None);
        }
        let start = self.next_cursor(orders.len());
        for order in orders.iter().cycle().skip(start).take(orders.len()) {
            if waiting && self.engine.order_settings(order)?.live() {
                if self.disk.low() {
                    self.report(&format!("The disk is almost full, so {order} starts no new task. Free some space, and it goes on by \
                                          itself."));
                }
                continue;
            }
            if let Some(task) = self.engine.claim(order, loop_id)? {
                return Ok(Some((order.clone(), task)));
            }
        }
        self.state.lock().quiet = Some(Quiet { stamp, waiting, at: Instant::now() });
        Ok(None)
    }

    fn next_cursor(&self, len: usize) -> usize {
        let mut st = self.state.lock();
        let start = st.rr % len;
        st.rr += 1;
        start
    }

    /// A panic in the task loop is an error of this task: it is logged, and the task goes back to the ready list.
    fn run_task(&self, loop_id: &str, order: &str, task: &str) {
        let Err(panic) = catch_unwind(AssertUnwindSafe(|| self.work.run(order, task, loop_id))) else { return };
        let text = format!("{loop_id} stopped on {task} with an error: {}", panic_text(panic.as_ref()));
        if let Err(e) = self.engine.log(order, "error", &text, Some(task), Some(loop_id)) {
            self.report(&format!("could not write the error event: {e}"));
        }
        // the loop no longer holds the task when it was posted, or when it went to the foundry: then this does nothing
        let _ = self.engine.release(order, task, loop_id, "The loop hit an error, so the task is free again.");
    }

    /// Prints a loop's error on stderr, at most once a minute for the same text.
    fn report(&self, text: &str) {
        let at = Instant::now();
        {
            let mut st = self.state.lock();
            if st.reported.get(text).is_some_and(|last| at.duration_since(*last) < REPORT_GAP) {
                return;
            }
            st.reported.insert(text.to_string(), at);
        }
        note(text);
    }
}

/// The lowest loop-NN id that is free: not a loop, and not a retiring loop whose thread still runs.
fn free_id(st: &PoolState) -> String {
    let mut n = 1;
    loop {
        let id = format!("loop-{n:02}");
        let retiring_alive = st.retiring.get(&id).is_some_and(|r| r.alive());
        if !st.loops.contains_key(&id) && !retiring_alive {
            return id;
        }
        n += 1;
    }
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        text.to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "an unknown error".into()
    }
}

/// Every `interval`, refreshes each open order (expires leases, derives statuses, finishes orders).
pub struct Supervisor {
    engine: Arc<Engine>,
    interval: Duration,
    running: Mutex<Option<Running>>,
}

struct Running {
    stop: Arc<Signal>,
    ended: Arc<Signal>,
    thread: JoinHandle<()>,
}

impl Supervisor {
    pub fn new(engine: Arc<Engine>, interval: Duration) -> Supervisor {
        Supervisor { engine, interval, running: Mutex::new(None) }
    }

    pub fn start(&self) {
        let mut running = self.running.lock();
        if running.as_ref().is_some_and(|r| r.alive()) {
            return;
        }
        let stop = Arc::new(Signal::new());
        let ended = Arc::new(Signal::new());
        let (engine, interval, t_stop, t_ended) = (self.engine.clone(), self.interval, stop.clone(), ended.clone());
        let spawned = std::thread::Builder::new().name("supervisor".into()).spawn(move || {
            let _ended = Ended(t_ended);
            while !t_stop.is_set() {
                // a panic must not end the supervisor: leases would never expire again
                if let Err(panic) = catch_unwind(AssertUnwindSafe(|| refresh_open(&engine))) {
                    note(format!("the supervisor hit an error and goes on: {}", panic_text(panic.as_ref())));
                }
                t_stop.wait(interval.as_secs_f64());
            }
        });
        match spawned {
            Ok(thread) => *running = Some(Running { stop, ended, thread }),
            Err(e) => note(format!("the supervisor could not start: {e}")),
        }
    }

    pub fn stop(&self, timeout: Duration) {
        let Some(running) = self.running.lock().take() else { return };
        running.stop.set();
        if running.thread.thread().id() != std::thread::current().id() && running.ended.wait(timeout.as_secs_f64()) {
            let _ = running.thread.join();
        }
    }

    /// Whether the supervisor's thread is running (for the server's tests).
    pub fn running(&self) -> bool {
        self.running.lock().as_ref().is_some_and(Running::alive)
    }

    pub fn tick(&self) {
        refresh_open(&self.engine);
    }
}

impl Running {
    fn alive(&self) -> bool {
        !self.ended.is_set()
    }
}

fn refresh_open(engine: &Engine) {
    let ids = match engine.open_orders() {
        Ok(ids) => ids,
        Err(e) => return note(format!("could not list the open orders: {e}")),
    };
    for oid in ids {
        if let Err(e) = engine.refresh(&oid) {
            note(format!("refresh failed for {oid}: {e}"));
        }
    }
}

#[cfg(test)]
#[path = "loops_tests.rs"]
mod tests;
