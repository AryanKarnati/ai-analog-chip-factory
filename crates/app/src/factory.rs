//! One runs folder and everything that works on it: what the web server and the command line both start from.

use crate::taskloop::TaskLoop;
use chrono::{Local, TimeZone};
use factory_agents::backends::backend_factory;
use factory_agents::machine::Machine;
use factory_core::Result;
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{OrderStatus, Settings};
use factory_core::store::{OrderUpdate, Store};
use factory_core::tools::ToolRegistry;
use factory_core::util::{cannot_write, plain_path};
use factory_engine::Engine;
use factory_guard::crash::LastEnd;
use factory_guard::{Guard, Limits, Place, queue};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How the note begins of an order that was paused because the factory was cut off while it ran.
pub const CUT_OFF: &str = "The factory was cut off";
/// How such a note ends. `Factory::start_order` takes a note with this end away.
const PRESS_START: &str = "Press Start to go on.";

pub struct Factory {
    pub runs_dir: PathBuf,
    pub store: Arc<Store>,
    pub blueprint: Arc<Blueprint>,
    pub tools: Arc<ToolRegistry>,
    pub engine: Arc<Engine>,
    pub machine: Arc<Machine>,
    pub guard: Arc<Guard>,
}

impl Factory {
    /// Opens a runs folder; it is made when it is not there. `settings` None: the ones that are saved in it.
    pub fn open(runs_dir: &Path, settings: Option<Settings>, machine: Arc<Machine>, guard: Arc<Guard>) -> Result<Factory> {
        let runs_dir = plain_path(runs_dir);
        std::fs::create_dir_all(&runs_dir).map_err(|e| cannot_write(&runs_dir, &e))?;
        let store = Arc::new(Store::open(&runs_dir.join("factory.sqlite"))?);
        let blueprint = Arc::new(Blueprint::load(None)?);
        let tools = Arc::new(ToolRegistry::new(&blueprint, None, &runs_dir));
        let engine = Arc::new(Engine::new(store.clone(), blueprint.clone(), &runs_dir, settings, tools.clone())?);
        let factory = Factory { runs_dir, store, blueprint, tools, engine, machine, guard };
        factory.set_limits();
        Ok(factory)
    }

    pub fn task_loop(&self) -> TaskLoop {
        let backends = backend_factory(self.guard.clone(), self.machine.clone());
        TaskLoop::new(self.engine.clone(), self.tools.clone(), &self.runs_dir, self.guard.clone(), self.machine.clone(), backends)
    }

    /// Tells the guard how much memory agents and tests may use, from the factory's settings. Called again when they change.
    pub fn set_limits(&self) {
        let s = self.engine.settings();
        if let Some(limits) = work_out_limits(s.memory_limit_gb, s.agent_memory_gb) {
            self.guard.set_limits(limits);
        }
    }

    /// Sets an order running. A note that only said why it had been paused goes away.
    pub fn start_order(&self, id: &str) -> Result<()> {
        self.engine.check_own_tools(id)?;
        self.engine.set_order_status(id, OrderStatus::Running, "")?;
        if self.store.get_order(id)?.is_some_and(|o| o.note.is_some_and(|n| n.ends_with(PRESS_START))) {
            self.store.update_order(id, OrderUpdate { note: Some(String::new()), ..OrderUpdate::default() })?;
        }
        Ok(())
    }

    /// Looks at this computer when an order starts. What it finds is information for the person: an error in it stops nothing.
    pub fn check_machine(&self, id: &str) {
        let _ = self.engine.check_machine(id, &self.machine.versions());
    }

    /// `check_machine` on a thread of its own, so that nobody waits for the programs it asks.
    pub fn check_machine_soon(&self, id: &str) {
        let (engine, machine, id) = (self.engine.clone(), self.machine.clone(), id.to_string());
        std::thread::spawn(move || {
            let _ = engine.check_machine(&id, &machine.versions());
        });
    }

    /// When the last factory in this folder was cut off (a crash, a power cut), or left no note of how it ended (the Python
    /// factory never did), every live order that was running waits for a person now: it uses their plan, and it may have been
    /// the reason. Dry runs go on by themselves. Returns the paused orders.
    pub fn pause_after_crash(&self, last: LastEnd) -> Result<Vec<String>> {
        let what = match last {
            LastEnd::Clean => return Ok(Vec::new()),
            LastEnd::CutOff { last_seen } => format!("{CUT_OFF} around {} while this order ran", clock(last_seen)),
            LastEnd::NoNote => "This order was running when the factory before this one ended".to_string(),
        };
        let note = format!("{what}, so it waits for you. Every finished task is kept. {PRESS_START}");
        let mut paused = Vec::new();
        for id in self.engine.running_orders()? {
            if self.engine.order_settings(&id)?.live() {
                self.engine.set_order_status(&id, OrderStatus::Paused, &note)?;
                paused.push(id);
            }
        }
        Ok(paused)
    }
}

/// The guard of a factory that runs agents, with the limits of the default settings until `Factory::open` reads the saved ones.
pub fn new_guard(place: Place) -> Arc<Guard> {
    Guard::new(work_out_limits(0.0, 0.0).unwrap_or(Limits { total: factory_guard::GB, per_job: factory_guard::GB }), place)
}

/// None when this computer does not say how much memory it has.
fn work_out_limits(memory_limit_gb: f64, agent_memory_gb: f64) -> Option<Limits> {
    let computer = queue::system_memory_probe()()?.total;
    Some(Limits::work_out(computer, memory_limit_gb, agent_memory_gb))
}

/// A unix time as a person reads it here: "21:07", or "21:07 on 2026-12-22" when that is not today.
fn clock(at: f64) -> String {
    let Some(time) = Local.timestamp_opt(at as i64, 0).single() else { return "an unknown time".into() };
    if time.date_naive() == Local::now().date_naive() {
        time.format("%H:%M").to_string()
    } else {
        time.format("%H:%M on %Y-%m-%d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::presets::{order_form, settings_preset};
    use serde_json::json;

    #[test]
    fn after_a_crash_live_orders_wait_for_a_person_and_dry_runs_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let f = Factory::open(&dir.path().join("runs"), None, Machine::here(), Guard::off()).unwrap();
        let form = order_form(&json!({"preset": "pilot"})).unwrap();
        let dry = f.engine.place_order(&form).unwrap();
        f.engine.update_settings(&settings_preset("live").unwrap()).unwrap();
        let live = f.engine.place_order(&form).unwrap();
        f.start_order(&live).unwrap();
        let status = |id: &str| f.store.get_order(id).unwrap().unwrap();
        let note = |id: &str| status(id).note.unwrap_or_default();

        assert!(f.pause_after_crash(LastEnd::Clean).unwrap().is_empty());
        assert_eq!(status(&live).status, OrderStatus::Running);

        assert_eq!(f.pause_after_crash(LastEnd::CutOff { last_seen: factory_core::util::now() }).unwrap(), [live.as_str()]);
        assert_eq!((status(&live).status, status(&dry).status), (OrderStatus::Paused, OrderStatus::Running));
        assert!(note(&live).starts_with(CUT_OFF) && note(&live).ends_with("Press Start to go on."));

        f.start_order(&live).unwrap();
        assert_eq!((status(&live).status, note(&live).as_str()), (OrderStatus::Running, ""));

        // the Python factory left no note at all
        assert_eq!(f.pause_after_crash(LastEnd::NoNote).unwrap(), [live.as_str()]);
        assert_eq!(note(&live), "This order was running when the factory before this one ended, so it waits for you. Every \
                                 finished task is kept. Press Start to go on.");
        f.start_order(&live).unwrap();
        assert_eq!(note(&live), "");
    }

    #[test]
    fn an_order_that_starts_again_after_an_update_accepts_the_factorys_new_rulers() {
        // F31: check-rules got a new version six minutes after an order was placed, and every try that used it failed
        let dir = tempfile::tempdir().unwrap();
        let f = Factory::open(&dir.path().join("runs"), None, Machine::here(), Guard::off()).unwrap();
        let id = f.engine.place_order(&order_form(&json!({"preset": "pilot"})).unwrap()).unwrap();
        let mut old = f.store.latest(&id, "tools", "check-rules").unwrap().unwrap().value;
        let real = old["sha256"].clone();
        old["sha256"] = json!("0".repeat(64)); // the version the order had locked
        f.store.put_entry(&id, "tools", "check-rules", &old, factory_core::store::Put::by("factory")).unwrap();
        let problems = || {
            let to = tempfile::tempdir().unwrap();
            let got = f.tools.materialize(&id, &f.store, to.path(), &["check-rules".to_string()]).unwrap();
            f.tools.verify_rulers(to.path(), &got.expected)
        };
        assert_eq!(problems(), ["check-rules (file changed)"]);
        f.start_order(&id).unwrap();
        assert!(problems().is_empty());
        assert_eq!(f.store.latest(&id, "tools", "check-rules").unwrap().unwrap().value["sha256"], real);
    }

    #[test]
    fn a_time_of_another_day_names_the_day() {
        assert_eq!(clock(factory_core::util::now()).len(), 5);
        assert!(clock(1_700_000_000.0).contains(" on 2023-11-1"));
    }
}
