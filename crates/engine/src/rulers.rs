//! Rulers and tools that change, and the computer they run on.

use crate::Engine;
use crate::core::{MACHINE_KEY, TOOL_REDO, runs_again, same, show, task_of};
use crate::council::reason_of;
use factory_core::Result;
use factory_core::contracts::Status;
use factory_core::store::Put;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;

impl Engine {
    /// The checker writes a missing ruler (DESIGN 5.5 A). True only if it was missing and is now locked.
    pub fn register_ruler(&self, order_id: &str, task_id: &str, name: &str, source: &Path, description: &str) -> Result<bool> {
        let d = self.task_def(order_id, task_id)?;
        if !d.has_tool(name) || !self.blueprint.is_ruler(name) || !self.tool_has_status(order_id, name, "missing")? {
            return Ok(false);
        }
        let (rel, sha, _) = self.stash(order_id, &format!("tools/{name}"), source)?;
        self.change(order_id, || {
            if !self.tool_has_status(order_id, name, "missing")? {
                return Ok(false);
            }
            let mut value = self.tool_entry(order_id, name)?;
            value.insert("description".into(), json!(description));
            value.insert("ruler".into(), json!(true));
            value.insert("status".into(), json!("ready"));
            value.insert("path".into(), json!(rel));
            value.insert("sha256".into(), json!(sha));
            value.insert("written_for".into(), json!(task_id));
            value.entry("builders").or_insert_with(|| json!(self.blueprint.tool_builders(name)));
            self.store.put_entry(order_id, "tools", name, &Value::Object(value), Put::by("checker"))?;
            let names = [name.to_string()];
            self.stale_on_tool_change(order_id, Some(&names[..]), Some(task_id))?;
            self.note(
                order_id,
                "tool",
                format!("The checker of {task_id} wrote the missing ruler {name}. It is locked from now on."),
                Some(task_id),
            )?;
            Ok(true)
        })
    }

    /// Accept a council vote to change a ready ruler (DESIGN 5.5 A). False when it is not allowed.
    pub fn change_ruler(&self, order_id: &str, task_id: &str, name: &str, source: &Path, description: &str, record: &Value)
        -> Result<bool> {
        let d = self.task_def(order_id, task_id)?;
        if !d.has_tool(name) || !self.blueprint.is_ruler(name) || !self.tool_has_status(order_id, name, "ready")? {
            return Ok(false);
        }
        let (rel, sha, _) = self.stash(order_id, &format!("tools/{name}"), source)?;
        self.change(order_id, || {
            self.refresh(order_id)?;
            if !self.tool_has_status(order_id, name, "ready")? {
                return Ok(false);
            }
            let mut value = self.tool_entry(order_id, name)?;
            value.insert("description".into(), json!(description));
            value.insert("status".into(), json!("ready"));
            value.insert("path".into(), json!(rel));
            value.insert("sha256".into(), json!(sha));
            value.insert("changed_by".into(), json!("council"));
            value.insert("council".into(), record.get("id").cloned().unwrap_or(Value::Null));
            self.store.put_entry(order_id, "tools", name, &Value::Object(value), Put::by("council"))?;
            let judged = self.reopen_for_ruler(order_id, task_id, record, name)?;
            self.stale_on_tool_change(order_id, Some(&[name.to_string()][..]), None)?;
            let mut text = format!("The council accepted {task_id}'s change to the ruler {name}.");
            if !judged.is_empty() {
                text += &format!(" What it judged is tested again: {}.", judged.join(", "));
            }
            self.note_with(order_id, "tool", text, Some(task_id), None, json!({"ruler": name, "tested": judged}))?;
            self.mark(order_id);
            self.refresh(order_id)?;
            Ok(true)
        })
    }

    /// A changed ruler tests again every posted task that lists it, and the tasks the council named (DESIGN 5.5 A).
    ///
    /// The task that asked is left out. Returns the posted tasks that list the ruler, in graph order, for the event.
    fn reopen_for_ruler(&self, order_id: &str, task_id: &str, record: &Value, ruler: &str) -> Result<Vec<String>> {
        let graph = self.graph(order_id)?;
        let why = reason_of(task_id, record, Some(ruler));
        let named = self.known_reopens(order_id, task_id, record, &graph)?;
        let mut judged = vec![];
        for (tid, d) in &graph.tasks {
            if tid != task_id && d.has_tool(ruler) && self.store.get_state(order_id, tid)?.result_version >= 1 {
                judged.push(tid.clone());
            }
        }
        let mut targets: Vec<String> = vec![];
        for tid in named.iter().chain(&judged) {
            if !targets.contains(tid) {
                targets.push(tid.clone());
            }
        }
        for tid in targets {
            if tid != task_id && task_of(&graph, &tid)?.kind != "outside" {
                let mut st = self.store.get_state(order_id, &tid)?;
                self.reopen_one(order_id, &mut st, &why)?;
            }
        }
        Ok(judged)
    }

    /// Whether the tool's latest entry has this status.
    fn tool_has_status(&self, order_id: &str, name: &str, status: &str) -> Result<bool> {
        let entry = self.store.latest(order_id, "tools", name)?;
        Ok(entry.is_some_and(|e| e.value.get("status").and_then(Value::as_str) == Some(status)))
    }

    /// The tool's latest entry as a map (empty when it holds no map).
    fn tool_entry(&self, order_id: &str, name: &str) -> Result<Map<String, Value>> {
        let entry = self.store.latest(order_id, "tools", name)?;
        Ok(entry.and_then(|e| e.value.as_object().cloned()).unwrap_or_default())
    }

    /// A tool got a new version: every posted task whose redo says so reruns (DESIGN 5.5 flow-check).
    ///
    /// tools: the tools that changed, and only tasks that list one of them count. None: any tool or the process kit
    /// changed, so every task whose redo says so counts. A task at work restarts, the others go stale.
    /// Returns the tasks, in graph order.
    pub(crate) fn stale_on_tool_change(&self, order_id: &str, tools: Option<&[String]>, exclude: Option<&str>)
        -> Result<Vec<String>> {
        let graph = self.graph(order_id)?;
        let mut out = vec![];
        for (tid, d) in &graph.tasks {
            if exclude == Some(tid.as_str()) || !d.redo.as_deref().is_some_and(|r| r.contains(TOOL_REDO)) {
                continue;
            }
            if tools.is_some_and(|names| !names.iter().any(|t| d.has_tool(t))) {
                continue;
            }
            let mut st = self.store.get_state(order_id, tid)?;
            if st.result_version < 1 {
                continue;
            }
            if st.status == Status::Active {
                st.restart = true;
            } else {
                st.stale = true;
            }
            self.store.save_state(&st)?;
            out.push(tid.clone());
        }
        if !out.is_empty() {
            self.mark(order_id);
        }
        Ok(out)
    }

    /// The factory's own tools may have a new version since the order locked them: the factory was updated in between. The
    /// order's page takes the new version, and every posted task that lists the tool is tested again with it. A tool that a
    /// task, the checker or the council put on the page is left alone. Called only when an order starts, never while its
    /// agents work, so the lock on a ruler holds as before (DESIGN 5.5 A). Returns the tools that changed.
    pub fn check_own_tools(&self, order_id: &str) -> Result<Vec<String>> {
        let own = self.tools.seed_entries()?;
        self.change(order_id, || {
            let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
            let mut changed = vec![];
            for seed in &own {
                let (name, path, sha) = (text(seed.get("name")), text(seed.get("path")), text(seed.get("sha256")));
                let mut value = self.tool_entry(order_id, &name)?;
                let locked = text(value.get("sha256"));
                if path.is_empty() || sha.is_empty() || locked.is_empty() || locked == sha || text(value.get("path")) != path {
                    continue;
                }
                value.insert("sha256".into(), json!(sha));
                value.insert("description".into(), seed.get("description").cloned().unwrap_or(Value::Null));
                value.insert("changed_by".into(), json!("update"));
                self.store.put_entry(order_id, "tools", &name, &Value::Object(value), Put::by("factory"))?;
                changed.push(name);
            }
            if changed.is_empty() {
                return Ok(changed);
            }
            self.refresh(order_id)?;
            let graph = self.graph(order_id)?;
            let mut judged = vec![];
            for (tid, d) in &graph.tasks {
                let mut st = self.store.get_state(order_id, tid)?;
                if st.result_version < 1 || !changed.iter().any(|t| d.has_tool(t)) {
                    continue;
                }
                if st.status == Status::Active {
                    st.restart = true;
                } else {
                    st.stale = true;
                }
                self.store.save_state(&st)?;
                judged.push(tid.clone());
            }
            let mut said = format!("The factory was updated. New version of its own tools: {}.", changed.join(", "));
            if !judged.is_empty() {
                said += &format!(" What they judged is tested again: {}.", judged.join(", "));
            }
            self.note_with(order_id, "tool", said, None, None, json!({"updated": changed.clone(), "tested": judged}))?;
            self.mark(order_id);
            self.refresh(order_id)?;
            Ok(changed)
        })
    }

    /// Keeps what this computer runs (DESIGN 7.4). The first time it only stores them; a change reruns the tasks that care.
    pub fn check_machine(&self, order_id: &str, versions: &Value) -> Result<Vec<String>> {
        self.change(order_id, || {
            self.refresh(order_id)?;
            let Some(prev) = self.store.latest(order_id, "tools", MACHINE_KEY)? else {
                self.store.put_entry(order_id, "tools", MACHINE_KEY, versions, Put::by("factory"))?;
                return Ok(vec![]);
            };
            let old = prev.value.as_object().cloned().unwrap_or_default();
            let new = versions.as_object().cloned().unwrap_or_default();
            let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
            let null = Value::Null;
            let diff: Vec<String> = keys
                .into_iter()
                .filter(|k| !same(old.get(*k).unwrap_or(&null), new.get(*k).unwrap_or(&null)))
                .cloned()
                .collect();
            if diff.is_empty() {
                return Ok(vec![]);
            }
            self.store.put_entry(order_id, "tools", MACHINE_KEY, versions, Put::by("factory"))?;
            let stale = self.stale_on_tool_change(order_id, None, None)?;
            let changes: Vec<String> = diff
                .iter()
                .map(|k| format!("{k} {} → {}", show(old.get(k).unwrap_or(&null)), show(new.get(k).unwrap_or(&null))))
                .collect();
            let mut text = format!("This computer changed: {}.", changes.join(", "));
            if !stale.is_empty() {
                text += &format!(" {}", runs_again(&stale));
            }
            self.note_with(order_id, "order", text, None, None, json!({"changed": diff.clone()}))?;
            self.mark(order_id);
            self.refresh(order_id)?;
            Ok(diff)
        })
    }
}
