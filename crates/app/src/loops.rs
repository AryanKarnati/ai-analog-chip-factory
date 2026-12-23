//! The loop pool (DESIGN.md §8.1): maker loops that take ready tasks from running orders, and the supervisor that expires
//! leases on open orders. Each loop is a thread; the work itself is `TaskLoop::run`.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::taskloop::TaskLoop;
use factory_engine::Engine;
use factory_guard::Guard;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// A loop with nothing to do looks again this often.
pub const IDLE: Duration = Duration::from_millis(200);
/// How often the supervisor refreshes every open order.
pub const SUPERVISE: Duration = Duration::from_secs(1);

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
}

impl LoopPool {
    pub fn new(engine: Arc<Engine>, guard: Arc<Guard>, work: Arc<dyn Work>, size: i64) -> Arc<LoopPool> { todo!() }

    pub fn start(self: &Arc<Self>) { todo!() }

    /// Cancels the agents in flight, asks every loop to stop, then waits up to `timeout` in total.
    pub fn stop(&self, timeout: Duration) { todo!() }

    /// Adds loops, or stops the highest-numbered ones (each finishes its current task first).
    pub fn resize(self: &Arc<Self>, n: i64) { todo!() }

    /// `[{"loop", "order", "task", "since", "alive"}, …]`, in the order of the loops' names.
    pub fn status(&self) -> Vec<Value> { todo!() }
}

/// Every `interval`, refreshes each open order (expires leases, derives statuses, finishes orders).
pub struct Supervisor {
    engine: Arc<Engine>,
    interval: Duration,
}

impl Supervisor {
    pub fn new(engine: Arc<Engine>, interval: Duration) -> Supervisor { todo!() }
    pub fn start(&self) { todo!() }
    pub fn stop(&self, timeout: Duration) { todo!() }
    pub fn tick(&self) { todo!() }
}
