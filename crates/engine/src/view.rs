//! What the website draws (DESIGN §4.11).

use crate::Engine;
use crate::core::moving;
use factory_core::contracts::{FOUNDRY_LEASE, OrderStatus, Settings, Status};
use factory_core::py;
use factory_core::{Error, Result};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// The key a status is counted under in the snapshot's `counts`.
fn count_key(status: Status) -> &'static str {
    match status {
        Status::Done => "done",
        Status::Active => "active",
        Status::Ready => "ready",
        Status::Blocked => "blocked",
        Status::Person => "person",
    }
}

impl Engine {
    /// What the dashboard draws (DESIGN §4.11). Read every second, so it stays cheap: `after_event` says which log lines
    /// the page already has.
    pub fn snapshot(&self, order_id: &str, after_event: i64) -> Result<Value> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let order = self.order(order_id)?;
        let graph = self.graph(order_id)?;
        let states = self.states(order_id)?;
        let mut counts: IndexMap<&str, i64> = ["done", "active", "ready", "blocked", "person"].map(|k| (k, 0_i64)).into_iter().collect();
        let mut tasks = Map::new();
        let mut waiting = Vec::new();
        for (tid, d) in &graph.tasks {
            let st = states.get(tid).ok_or_else(|| Error::not_found(tid))?;
            if let Some(count) = counts.get_mut(&count_key(st.status)) {
                *count += 1;
            }
            let mut row = json!({
                "status": st.status.as_str(),
                "step": st.step.as_str(),
                "tries": st.tries,
                "progress": st.progress,
                "lease": st.lease,
                "stale": st.stale,
                "restart": st.restart,
                "result_version": st.result_version,
                "spent_usd": st.spent_usd,
                "spent_total_usd": st.spent_total_usd,
                "cap_usd": st.cap_usd,
                "errors": st.errors,
                "councils": st.councils,
                "last_outcome": st.last_outcome,
                "failed": st.last_outcome.as_deref() == Some("fail"),
                "dynamic": d.dynamic,
                "note": st.note,
            });
            if matches!(d.kind.as_str(), "person" | "outside") && st.status == Status::Blocked {
                row["waits_for"] = json!(moving(&graph, &states, tid));
            }
            if !st.reopened.is_empty() {
                row["reopened"] = json!(st.reopened);
            }
            tasks.insert(tid.clone(), row);
            if st.status == Status::Person {
                let label = d.sign.as_deref().filter(|s| !s.is_empty()).unwrap_or("Sign");
                waiting.push(json!({"task": tid, "kind": "sign", "label": label}));
            } else if st.status == Status::Active && st.lease.as_deref() == Some(FOUNDRY_LEASE) {
                waiting.push(json!({"task": tid, "kind": "foundry", "label": "Record the foundry's answer"}));
            }
        }
        let ready: Vec<&String> = graph.rank.iter().filter(|tid| states.get(*tid).is_some_and(|s| s.status == Status::Ready)).collect();
        let leases: Vec<Value> = states
            .iter()
            .filter(|(_, st)| st.status == Status::Active)
            .filter_map(|(tid, st)| {
                let loop_id = st.lease.as_deref().filter(|l| !l.is_empty())?;
                Some(json!({"loop": loop_id, "task": tid, "step": st.step.as_str(), "progress": st.progress,
                            "since": st.updated_at}))
            })
            .collect();
        let events = self
            .store
            .events(order_id, after_event, 200, true)?
            .iter()
            .map(|e| serde_json::to_value(e).map_err(|err| Error::other(err.to_string())))
            .collect::<Result<Vec<Value>>>()?;
        let spent = factory_core::py::sum(states.values().map(|st| st.spent_total_usd));
        let settings = Settings::from_value(&order.settings);
        let stages: Map<String, Value> = self
            .stage_money(order_id)?
            .into_iter()
            .map(|(stage, money)| (stage, json!({"spent": money.spent, "cap": money.cap})))
            .collect();
        let finished = order.status == OrderStatus::Finished;
        let finish_text = if finished { json!(self.finish_text(order_id)?) } else { Value::Null };
        let last_event = self.store.last_event_id(order_id)?;
        Ok(json!({
            "order": {"id": order.id, "name": order.name, "status": order.status.as_str(), "note": order.note,
                      "created_at": order.created_at, "finished_at": order.finished_at, "form": order.form},
            "counts": counts,
            "tasks": tasks,
            "ready": ready,
            "leases": leases,
            "waiting": waiting,
            "events": events,
            "last_event": last_event,
            "spent_usd": spent,
            "p5_ok": settings.p5_ok(),
            "live": settings.live(),
            "order_cap_usd": settings.order_cap_usd,
            "hold": self.holding(order_id),
            "finished": finished,
            "finish_text": finish_text,
            "stages": stages,
            "running": order.status == OrderStatus::Running,
        }))
    }

    /// The blueprint JSON with the order's own task list, each task carrying state, tries, progress, lease.
    pub fn order_spec(&self, order_id: &str) -> Result<Value> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let graph = self.graph(order_id)?;
        let states = self.states(order_id)?;
        let mut spec = self.blueprint.raw.clone();
        let raw_by_id: HashMap<String, Value> = spec["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| Some((t["id"].as_str()?.to_string(), t.clone())))
            .collect();
        let mut out = Vec::new();
        for (tid, d) in &graph.tasks {
            let st = states.get(tid).ok_or_else(|| Error::not_found(tid))?;
            let active = st.status == Status::Active;
            let mut base = raw_by_id.get(tid).filter(|raw| py::truthy(raw)).cloned().unwrap_or_else(|| d.to_value());
            base["state"] = json!(st.status.as_str());
            base["tries"] = json!(st.tries);
            base["progress"] = if active { json!(st.progress) } else { Value::Null };
            base["lease"] = if active { json!(st.lease) } else { Value::Null };
            base["dynamic"] = json!(d.dynamic);
            out.push(base);
        }
        spec["tasks"] = Value::Array(out);
        Ok(spec)
    }
}
