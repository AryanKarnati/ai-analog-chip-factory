//! `run`: an order runs headlessly until it finishes.
//!
//! The run is split in three. `may_start` decides whether the order may go on (the checks of a live order, and the orders that
//! are finished). `follow` looks at the order again and again, prints what happened and signs the person tasks when asked. `run_as`
//! puts the engine, the loops and the supervisor around them.

use super::orders::event_line;
use super::serve::{keep_beating, memory_line, waiting_for_start};
use super::{Console, Run, no_order, open_with_agents};
use crate::factory::Factory;
use crate::loops::{LoopPool, Supervisor, Work};
use factory_core::contracts::{OrderRow, OrderStatus, Settings};
use factory_core::py;
use factory_core::util::outlives_terminal;
use factory_core::{Error, Result, presets};
use factory_guard::{Guard, Place};
use factory_guard::crash::RunLock;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// How often the supervisor refreshes the open orders, and how long `follow` waits between two looks.
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// A look that brought this many events may be followed at once by the next one.
const FULL_LOOK: usize = 200;
/// How long the loops and the supervisor may take to stop.
const STOP_WAIT: Duration = Duration::from_secs(10);
/// How often a wait looks for a stop signal.
const POLL: Duration = Duration::from_millis(50);
const AUTO_SIGNER: &str = "cli --auto-sign";
/// The stop signals that count: Ctrl+C, SIGTERM and a closed terminal.
const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
/// How many stop signals came.
static STOPS: AtomicUsize = AtomicUsize::new(0);

/// True when the order finished.
pub fn run(args: &Run, place: Place, con: &mut Console) -> Result<bool> {
    run_as(args, place, con, &|f| Arc::new(f.task_loop()), &check_here)
}

/// Looks at this computer for the order, and says what it found to the engine.
fn check_here(f: &Factory, id: &str) -> Result<()> {
    f.engine.check_machine(id, &f.machine.versions()).map(|_| ())
}

/// `run` with the work of the loops and the check of this computer chosen by the caller (the tests put in their own).
fn run_as(args: &Run, place: Place, con: &mut Console, work_of: &dyn Fn(&Factory) -> Arc<dyn Work>,
          check: &dyn Fn(&Factory, &str) -> Result<()>) -> Result<bool> {
    let address = format!("./run.sh run {}", args.order);
    // Held until this function ends: a second run in this folder is refused, and the lock says this run is over.
    let (lock, last) = RunLock::take(&args.runs.dir(), &address, &place)?;
    let lock = Arc::new(lock);
    keep_beating(&lock);
    let f = open_with_agents(&args.runs, place, con)?;
    // The other live orders wait for a person; this one is started below, because the person asked for it.
    let paused = f.pause_after_crash(last)?;
    lock.started();
    for id in paused.iter().filter(|id| **id != args.order) {
        con.say(waiting_for_start(id));
    }
    f.engine.recover()?;
    let order = f.store.get_order(&args.order)?.ok_or_else(|| no_order(&args.order))?;
    let settings = Settings::from_value(&order.settings);
    if let Some(done) = may_start(args, &order, &settings, con) {
        return Ok(done);
    }
    if settings.live() {
        con.say(memory_line(f.guard.limits()));
    }
    let last_shown = f.store.last_event_id(&args.order)?;
    f.start_order(&args.order)?;
    if order.status != OrderStatus::Running {
        // What this computer has is information for the person: a check that fails does not stop the run.
        let _ = check(&f, &args.order);
    }
    // Another order can still be marked as running, also a live one that costs money: nobody asked for it here.
    let pool = LoopPool::for_order(f.engine.clone(), f.guard.clone(), work_of(&f), f.engine.settings().pool_size, &args.order);
    let supervisor = Supervisor::new(f.engine.clone(), LOOK_EVERY);
    pool.start();
    supervisor.start();
    let stops = Stops::catch(f.guard.clone());
    let look = Look {
        snapshot: &mut |after| f.engine.snapshot(&args.order, after),
        sign: &mut |task| f.engine.sign(&args.order, task, AUTO_SIGNER, "", None, None),
        stop: &|| stops.asked(),
        pause: LOOK_EVERY,
    };
    let result = follow(args, last_shown, look, con);
    supervisor.stop(STOP_WAIT);
    pool.stop(STOP_WAIT);
    f.guard.stop_all();                          // nothing an agent started is left behind
    result
}

/// Decides whether the run may go on. None: it may. Some(ok): the run ends here with that result, after saying why.
fn may_start(args: &Run, order: &OrderRow, settings: &Settings, con: &mut Console) -> Option<bool> {
    if order.status == OrderStatus::Finished {
        con.say(format!("{} is already finished.", args.order));
        return Some(true);
    }
    if !settings.live() {
        return None;
    }
    if args.auto_sign {
        con.complain(format!("A person signs a live order: ./run.sh sign {} TASK --as NAME", args.order));
        return Some(false);
    }
    if live_start_ok(args, order, settings, con) { None } else { Some(false) }
}

/// Prints the checks and the limits of a live order, and says whether the run may go on. Real agents cost money.
fn live_start_ok(args: &Run, order: &OrderRow, settings: &Settings, con: &mut Console) -> bool {
    let items = con.machine.preflight(settings, Some(&order.form));
    for item in &items {
        let name = item["name"].as_str().unwrap_or_default();
        if py::truthy(&item["ok"]) {
            con.say(format!("Ready: {name}."));
        } else {
            con.say(format!("Not ready: {name}. {} Fix: {}", str_field(item, "why"), str_field(item, "fix")));
        }
    }
    for line in presets::start_lines(settings) {
        con.say(line);
    }
    let all_ready = items.iter().all(|item| py::truthy(&item["ok"]));
    if !all_ready && !args.anyway {
        con.complain("Not every check is ready. Fix the lines above, or give --anyway to start anyway.");
        return false;
    }
    if !args.yes {
        con.complain("This starts real agents that cost money and run commands on this computer. Give --yes to start.");
        return false;
    }
    true
}

fn str_field<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or_default()
}

/// What `follow` looks at and waits with: the order's snapshot after an event, a signature, a stop, and the pause between looks.
pub(crate) struct Look<'a> {
    pub snapshot: &'a mut dyn FnMut(i64) -> Result<Value>,
    pub sign: &'a mut dyn FnMut(&str) -> Result<()>,
    pub stop: &'a dyn Fn() -> bool,
    pub pause: Duration,
}

/// Follows the order until it finishes, is parked, runs out of time or is stopped. True when it finished.
fn follow(args: &Run, mut last: i64, look: Look, con: &mut Console) -> Result<bool> {
    let Look { snapshot, sign, stop, pause } = look;
    let deadline = deadline_of(args.timeout);
    let mut shown_hold = None;
    loop {
        if stop() {
            con.complain("Stopped. The order stays open; run it again to continue.");
            return Ok(false);
        }
        let snap = snapshot(last)?;
        show_hold(&snap["hold"], &mut shown_hold, con);
        let events = snap["events"].as_array().map_or(&[][..], Vec::as_slice);
        for ev in events {
            con.say(event_line(ev));
            last = last.max(ev["id"].as_i64().unwrap_or(last));
        }
        if args.auto_sign {
            sign_waiting(&snap, sign)?;
        }
        if py::truthy(&snap["finished"]) {
            con.say(snap["finish_text"].as_str().unwrap_or_default());
            return Ok(true);
        }
        if snap["order"]["status"] == "parked" {
            con.complain(format!("{} is parked: the council could not finish it. Run it again to try once more.", args.order));
            return Ok(false);
        }
        if deadline.is_some_and(|d| Instant::now() > d) {
            let seconds = py::fmt_g(args.timeout.unwrap_or_default());
            con.complain(format!("Timed out after {seconds} seconds. The order is still open."));
            return Ok(false);
        }
        if events.len() < FULL_LOOK {
            wait(pause, stop);
        }
    }
}

/// The moment the run gives up, when there is a time limit. A limit of 0 means none (as Python's `if args.timeout`); a
/// negative one has passed already.
fn deadline_of(timeout: Option<f64>) -> Option<Instant> {
    let seconds = timeout.filter(|s| *s != 0.0)?;
    let span = Duration::try_from_secs_f64(seconds.abs()).unwrap_or(Duration::MAX);
    let now = Instant::now();
    if seconds > 0.0 { now.checked_add(span) } else { Some(now.checked_sub(span).unwrap_or(now)) }
}

/// Prints a hold when it starts, and again only when it changes. Its reason is what a person reads.
fn show_hold(hold: &Value, shown: &mut Option<Value>, con: &mut Console) {
    if !py::truthy(hold) {
        *shown = None;
        return;
    }
    if shown.as_ref() == Some(hold) {
        return;
    }
    *shown = Some(hold.clone());
    let reason = hold.get("reason").unwrap_or(hold);
    con.say(format!("Waiting: {}", py::str_of(reason)));
}

/// Signs each person task that waits, as they appear. A task that cannot be signed yet is tried again on the next look.
fn sign_waiting(snap: &Value, sign: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
    for waiting in snap["waiting"].as_array().into_iter().flatten() {
        if waiting["kind"] != "sign" {
            continue;
        }
        let Some(task) = waiting["task"].as_str() else { continue };
        match sign(task) {
            Ok(()) | Err(Error::Invalid(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Waits for `pause`, and stops early when a stop signal came.
fn wait(pause: Duration, stop: &dyn Fn() -> bool) {
    let until = Instant::now() + pause;
    while !stop() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        thread::sleep(left.min(POLL));
    }
}

/// Counts the stop signals. Only an atomic is touched, which is allowed in a signal handler.
extern "C" fn on_stop(_signal: libc::c_int) {
    if STOPS.fetch_add(1, Ordering::SeqCst) > 1 {
        // SAFETY: _exit is safe to call from a signal handler; it ends the program at once, as a third Ctrl+C should.
        unsafe { libc::_exit(1) };
    }
}

/// Catches the stop signals while it lives, then gives back the handlers that were there before. The first signal ends the run
/// in good order. After the second one the agents' programs are stopped and the program ends.
struct Stops {
    before: Vec<(libc::c_int, libc::sighandler_t)>,
    over: Arc<AtomicBool>,
}

impl Stops {
    fn catch(guard: Arc<Guard>) -> Stops {
        STOPS.store(0, Ordering::SeqCst);
        let handler = on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: `handler` only touches an atomic and calls _exit (see on_stop).
        let before = STOP_SIGNALS.iter().filter(|s| **s != libc::SIGHUP || !outlives_terminal())
            .map(|&signal| (signal, unsafe { libc::signal(signal, handler) })).collect();
        let over = Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        thread::spawn(move || {
            while !ended.load(Ordering::SeqCst) {
                if STOPS.load(Ordering::SeqCst) > 1 {
                    guard.stop_all();
                    std::process::exit(1);
                }
                thread::sleep(POLL);
            }
        });
        Stops { before, over }
    }

    fn asked(&self) -> bool {
        STOPS.load(Ordering::SeqCst) > 0
    }
}

impl Drop for Stops {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        for (signal, old) in &self.before {
            // SAFETY: `old` is a handler that libc::signal returned for this signal.
            unsafe { libc::signal(*signal, *old) };
        }
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
