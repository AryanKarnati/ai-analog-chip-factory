//! Leases: who works on what. Claim, heartbeat, release, hold, give up, and what is left after a restart.

use crate::core::{HOLD_FIRST_S, HOLD_MAX_S, is_done, moving, task_of};
use crate::{Engine, Hold};
use chrono::{DateTime, Local};
use factory_core::blueprint::Graph;
use factory_core::contracts::{FOUNDRY_LEASE, OrderStatus, Status, Step, TaskState};
use factory_core::store::OrderUpdate;
use factory_core::util::{now, remove_tree};
use factory_core::{Error, Result};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Clears a task's lease and puts it back on the ready list (refresh decides the final status).
pub(crate) fn free(st: &mut TaskState) {
    st.lease = None;
    st.lease_expires = None;
    st.progress = None;
    st.status = Status::Ready;
    st.step = Step::Ready;
}

/// The ready task to work on next: the first in rank order. A task that stands on one which has to be done again now lets
/// that one go first, since it would otherwise run once more on what that one posts. When all it reads from is being
/// worked on, the next in rank order is taken; when nothing else is ready, it runs after all, so nothing ever waits idle.
fn next_task(graph: &Graph, states: &IndexMap<String, TaskState>) -> Result<Option<String>> {
    let mut ready = Vec::new();
    for tid in &graph.rank {
        let st = states.get(tid).ok_or_else(|| Error::not_found(tid))?;
        if st.status == Status::Ready && task_of(graph, tid)?.kind != "person" {
            ready.push(tid);
        }
    }
    for tid in &ready {
        let (mut at, mut seen) = (*tid, vec![*tid]);
        loop {
            let first = inputs_to_come(graph, states, at)?;
            if first.is_empty() {
                return Ok(Some(at.clone()));
            }
            // the first of them in rank order that nobody works on; a ring of reruns ends at a task seen before
            let Some(next) = ready.iter().find(|t| first.contains(t) && !seen.contains(t)) else { break };
            at = *next;
            seen.push(at);
        }
    }
    Ok(ready.first().map(|t| t.to_string()))
}

/// What a task stands on that is ready to be done again or being worked on. For a rerun that is all it reads from. A first
/// run starts on what there is, so for it only the tasks it needs count.
fn inputs_to_come<'a>(graph: &'a Graph, states: &IndexMap<String, TaskState>, task_id: &str) -> Result<Vec<&'a String>> {
    let rerun = states.get(task_id).is_some_and(|st| st.result_version >= 1);
    let uses = if rerun { graph.uses_of(task_id) } else { &[] };
    let coming = |t: &&String| {
        states.get(*t).is_some_and(|st| !is_done(st) && matches!(st.status, Status::Ready | Status::Active))
            && graph.tasks.get(*t).is_some_and(|d| d.kind != "person")
    };
    Ok(task_of(graph, task_id)?.needs.iter().chain(uses).filter(coming).collect())
}

/// A unix time as local time, or None when it is not a date this computer can show.
fn local_time(ts: f64) -> Option<DateTime<Local>> {
    if !ts.is_finite() {
        return None;
    }
    DateTime::from_timestamp(ts.floor() as i64, 0).map(|t| t.with_timezone(&Local))
}

/// Local time as HH:MM, with the day when it is not today.
fn clock(ts: f64) -> String {
    let Some(at) = local_time(ts) else { return "?".into() };
    let format = if at.date_naive() == Local::now().date_naive() { "%H:%M" } else { "%H:%M on %a %d %b" };
    at.format(format).to_string()
}

/// The folders under dir that are folders themselves (none when dir cannot be read).
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect()
}

/// What a crash left in an order's checker folder: its run folder, and the hidden tests and sealed items of every task.
fn leftovers(checker: &Path) -> Vec<PathBuf> {
    let mut out = vec![checker.join("run")];
    for first in subdirs(checker) {
        for second in subdirs(&first) {
            out.push(second.join("tests").join("hidden"));
            out.push(second.join("sealed"));
        }
    }
    out
}

impl Engine {
    /// At start-up: gives back every lease a loop held. Returns how many.
    pub fn recover(&self) -> Result<usize> {
        let _lock = self.store.lock();
        let mut count = 0;
        for oid in self.open_orders()? {
            for left in leftovers(&self.runs_dir.join(&oid).join("checker")) {
                remove_tree(&left);
            }
            count += self.change(&oid, || {
                let mut given_back = 0;
                let mut states = self.states(&oid)?;
                for st in states.values_mut() {
                    let Some(loop_id) = st.lease.clone().filter(|l| l != FOUNDRY_LEASE) else { continue };
                    let tid = st.task_id.clone();
                    free(st);
                    self.store.save_state(st)?;
                    let text = format!("The factory restarted. {tid} goes back to the ready list.");
                    self.note_with(&oid, "lease", text, Some(&tid), Some(&loop_id), json!({}))?;
                    given_back += 1;
                }
                Ok(given_back)
            })?;
            self.mark(&oid);
            self.refresh(&oid)?;
        }
        Ok(count)
    }

    pub fn claim(&self, order_id: &str, loop_id: &str) -> Result<Option<String>> {
        self.change(order_id, || {
            if self.holding(order_id).is_some() {
                return Ok(None);
            }
            self.refresh(order_id)?;
            if self.order(order_id)?.status != OrderStatus::Running {
                return Ok(None);
            }
            let cfg = self.order_settings(order_id)?;
            let spent = self.spent(order_id)?;
            if cfg.order_cap_usd > 0.0 && spent >= cfg.order_cap_usd {
                let note = format!("This order has spent ${spent:.2} on AI agents, its limit. Resume it to double the limit.");
                let change = OrderUpdate { status: Some(OrderStatus::Parked), note: Some(note.clone()), ..Default::default() };
                self.store.update_order(order_id, change)?;
                self.mark(order_id);
                self.note(order_id, "order", note, None)?;
                return Ok(None);
            }
            let graph = self.graph(order_id)?;
            let states = self.states(order_id)?;
            if let Some(tid) = &next_task(&graph, &states)? {
                let mut st = states.get(tid).cloned().ok_or_else(|| Error::not_found(tid))?;
                if !st.run_open {
                    let cfg = self.order_settings(order_id)?;
                    st.tries = 1;
                    st.run_open = true;
                    st.last_outcome = None;
                    st.spent_usd = 0.0; // cap_usd and max_tries are per run: a new run starts from the settings
                    st.cap_usd = cfg.cap_usd;
                    st.max_tries = cfg.max_tries;
                    st.councils = 0;
                }
                st.status = Status::Active;
                st.lease = Some(loop_id.into());
                st.lease_expires = Some(now() + cfg.lease_ttl_s);
                st.step = Step::Claim;
                st.progress = Some(0.0);
                st.restart = false;
                st.reopened_read = st.reopened.len();
                st.claim_inputs = self.current_versions(order_id, tid)?;
                if st.sit_owed && moving(&graph, &states, tid).is_empty() {
                    st.sit_owed = false; // this run is the sitting it was owed
                }
                self.store.save_state(&st)?;
                self.mark(order_id);
                self.note_with(order_id, "claim", format!("{loop_id} took {tid} on a lease."), Some(tid), Some(loop_id), json!({}))?;
                return Ok(Some(tid.clone()));
            }
            Ok(None)
        })
    }

    /// The service could not work (DESIGN 5.5 E): free the lease with no try or error counted, hold the order.
    ///
    /// A known retry_at is used as it is. Otherwise the wait starts at 60 s and doubles to 900 s while holds
    /// follow one another. Concurrent holds keep the later end and log only a new reason or a new minute.
    pub fn hold(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str, retry_at: Option<f64>) -> Result<()> {
        // a retry time this computer cannot show counts as none
        let retry_at = retry_at.filter(|at| local_time(*at).is_some());
        self.change(order_id, || {
            let time = now();
            let cur = self.kept.lock().holds.get(order_id).cloned();
            let (until, step) = match retry_at {
                // a reset time that has passed still gets the shortest wait
                Some(at) => (at.max(time + HOLD_FIRST_S), None),
                None => {
                    let step = match &cur {
                        Some(Hold { step: Some(prev), until, .. }) if *until > time => *prev,
                        Some(Hold { step: Some(prev), .. }) => (prev * 2.0).min(HOLD_MAX_S),
                        _ => HOLD_FIRST_S,
                    };
                    (time + step, Some(step))
                }
            };
            let until = match &cur {
                Some(c) if c.until > time => until.max(c.until),
                _ => until,
            };
            let mut st = self.store.get_state(order_id, task_id)?;
            if st.status == Status::Active && st.lease.as_deref() == Some(loop_id) {
                for a in self.store.attempts(order_id, Some(task_id))? {
                    if let Some(id) = a.id.filter(|_| a.outcome == "running") {
                        self.store.finish_attempt(id, "expired", a.cost_usd, reason)?;
                    }
                }
                free(&mut st);
                self.store.save_state(&st)?;
            }
            self.mark(order_id);
            let shown = clock(until);
            if cur.as_ref().is_none_or(|c| c.reason != reason || clock(c.until) != shown) {
                let text = format!("{reason} The factory waits until {shown} and goes on by itself.");
                self.note_with(order_id, "hold", text, Some(task_id), Some(loop_id), json!({}))?;
            }
            let hold = Hold { until, reason: reason.into(), step };
            self.kept.lock().holds.insert(order_id.into(), hold);
            self.refresh(order_id)?;
            Ok(())
        })
    }

    /// {"until": unix time, "reason"} while the order is held, else None.
    pub fn holding(&self, order_id: &str) -> Option<Value> {
        let _lock = self.store.lock();
        let kept = self.kept.lock();
        kept.holds.get(order_id).filter(|h| h.until > now()).map(|h| json!({"until": h.until, "reason": h.reason}))
    }

    /// Try again now. The doubling of the next hold is kept.
    pub fn clear_hold(&self, order_id: &str) -> Result<()> {
        let _lock = self.store.lock();
        if let Some(hold) = self.kept.lock().holds.get_mut(order_id) {
            hold.until = 0.0;
        }
        Ok(())
    }

    /// Extends the lease. False when the loop no longer holds the task (it must stop quietly).
    pub fn heartbeat(&self, order_id: &str, task_id: &str, loop_id: &str, step: Step, progress: Option<f64>) -> Result<bool> {
        self.change(order_id, || {
            self.refresh(order_id)?;
            let mut st = self.store.get_state(order_id, task_id)?;
            if st.status != Status::Active || st.lease.as_deref() != Some(loop_id) {
                return Ok(false);
            }
            st.lease_expires = Some(now() + self.order_settings(order_id)?.lease_ttl_s);
            st.step = step;
            if let Some(p) = progress {
                st.progress = Some(p);
            }
            self.store.save_state(&st)?;
            Ok(true)
        })
    }

    pub fn restart_requested(&self, order_id: &str, task_id: &str) -> Result<bool> {
        let _lock = self.store.lock();
        Ok(self.store.get_state(order_id, task_id)?.restart)
    }

    /// A loop restarts on the real numbers: clear the restart flag and read the current versions.
    pub fn begin_rerun(&self, order_id: &str, task_id: &str) -> Result<()> {
        self.change(order_id, || {
            let mut st = self.store.get_state(order_id, task_id)?;
            st.restart = false;
            st.reopened_read = st.reopened.len();
            st.claim_inputs = self.current_versions(order_id, task_id)?;
            self.store.save_state(&st)?;
            Ok(())
        })
    }

    /// Give the lease back; the task goes to whatever its state says.
    pub fn release(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str) -> Result<()> {
        self.change(order_id, || {
            self.refresh(order_id)?;
            self.require_lease(order_id, task_id, loop_id)?;
            let mut st = self.store.get_state(order_id, task_id)?;
            free(&mut st);
            self.store.save_state(&st)?;
            self.mark(order_id);
            let mut msg = format!("{loop_id} let go of {task_id}.");
            if !reason.is_empty() {
                msg.push(' ');
                msg.push_str(reason);
            }
            self.note_with(order_id, "lease", msg, Some(task_id), Some(loop_id), json!({}))?;
            self.refresh(order_id)?;
            Ok(())
        })
    }

    /// An error the loop could not recover from (not a failed test): log it, free the lease, count it.
    ///
    /// Three errors in a row park the order (DESIGN §5.4). errors resets on a post or when a person resumes.
    /// Never raises for a lease the loop does not hold.
    pub fn give_up(&self, order_id: &str, task_id: &str, loop_id: &str, reason: &str) -> Result<()> {
        self.change(order_id, || {
            let mut st = self.store.get_state(order_id, task_id)?;
            let text = format!("{task_id} stopped on an error: {reason}");
            self.note_with(order_id, "error", text, Some(task_id), Some(loop_id), json!({}))?;
            if st.status == Status::Active && st.lease.as_deref() == Some(loop_id) {
                free(&mut st);
            }
            st.errors += 1;
            self.store.save_state(&st)?;
            self.mark(order_id);
            let live = matches!(self.order(order_id)?.status, OrderStatus::Running | OrderStatus::Paused);
            if st.errors >= 3 && live {
                let note = format!("{task_id} hit the same error 3 times: {reason}. The order is parked until a person resumes it.");
                let change = OrderUpdate { status: Some(OrderStatus::Parked), note: Some(note.clone()), ..Default::default() };
                self.store.update_order(order_id, change)?;
                self.note_with(order_id, "error", note, Some(task_id), Some(loop_id), json!({}))?;
            }
            self.refresh(order_id)?;
            Ok(())
        })
    }
}
