//! Orders: placing, changing, pausing, what they inherit from earlier ones, and what they may spend.

use crate::core::{changed_fields, default_page, joined, order_number, show, task_of};
use crate::{Engine, holds_sealed, sealed_texts};
use factory_core::contracts::{Entry, FOUNDRY_LEASE, OrderRow, OrderStatus, Settings, Status, TaskDef, TaskState};
use factory_core::store::{Find, OrderUpdate, Put};
use factory_core::util::sha256_hex;
use factory_core::{Error, Result, py};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// What a stage has spent over all runs of its tasks, and its cap when it has one (DESIGN 5.5 cost schedule).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StageMoney {
    pub spent: f64,
    pub cap: Option<f64>,
}

/// A copy of a stored value with its "from" set: the value's own "from" when it has one, else where it came from.
fn copy_from(value: &Value, origin: &Value) -> Value {
    let mut out = value.as_object().cloned().unwrap_or_default();
    let from = value.get("from").filter(|f| py::truthy(f)).unwrap_or(origin);
    out.insert("from".into(), from.clone());
    Value::Object(out)
}

/// The files a library block names (none when it names none).
fn files_of(value: &Value) -> Vec<Value> {
    match value.get("files") {
        Some(files) if py::truthy(files) => files.as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The fields of an order form that are text. A list or an object there is refused, whoever sends the form.
const TEXT_FIELDS: [&str; 5] = ["name", "model", "decoding", "notes", "model_path"];

/// Refuses a form whose text fields hold a list or an object.
fn check_text_fields(form: &Value) -> Result<()> {
    for field in TEXT_FIELDS {
        if matches!(form.get(field), Some(Value::Array(_) | Value::Object(_))) {
            return Err(Error::invalid(format!("{field} must be text.")));
        }
    }
    Ok(())
}

/// How a card says that its task is made again with every change of the order.
const ORDER_CHANGES: &str = "The order changes";

/// Why the owner of the order wants a task done again, as its maker and its checker read it.
fn sent_back(question: &str, choice: &str) -> Value {
    json!({"by": "person", "question": question, "choice": choice, "argument": "", "ruler": null})
}

impl Engine {
    /// Creates an order from the form: every task, the first pages, then refresh. Returns the order id.
    pub fn place_order(&self, form: &Value) -> Result<String> {
        check_text_fields(form)?;
        self.store.transaction(|| {
            let settings = self.settings();
            let n = self.store.next_order_number()?;
            let oid = format!("order-{n}");
            let name = match form.get("name") {
                Some(v) if py::truthy(v) => py::str_of(v),
                _ => format!("Order {n}"),
            };
            let tasks: Vec<TaskDef> = self.blueprint.tasks.values().cloned().collect();
            self.store.create_order(&oid, &name, form, &settings.to_value(), &tasks)?;
            for t in &tasks {
                let state = TaskState { cap_usd: settings.cap_usd, max_tries: settings.max_tries, ..TaskState::new(&oid, &t.id) };
                self.store.save_state(&state)?;
            }
            self.store.put_entry(&oid, "orders", "order/form", form, Put::by("person"))?;
            for entry in self.tools.seed_entries()? {
                let key = entry["name"].as_str().unwrap_or_default();
                self.store.put_entry(&oid, "tools", key, &entry, Put::by("factory"))?;
            }
            for req in self.blueprint.req_ids() {
                let cited: Vec<&str> = tasks.iter().filter(|t| t.req.contains(&req)).map(|t| t.id.as_str()).collect();
                let planned = json!({"status": "planned", "tasks": cited});
                self.store.put_entry(&oid, "requests", &req, &planned, Put::by("factory"))?;
            }
            if !settings.autostart {
                self.store.update_order(&oid, OrderUpdate { status: Some(OrderStatus::Paused), ..Default::default() })?;
            }
            let model = match form.get("model") {
                Some(v) if py::truthy(v) => py::str_of(v),
                _ => "the model".into(),
            };
            let placed = format!("Order {n} placed: {model}. Every task waits for its needs, and tasks with none are ready.");
            self.note(&oid, "order", placed, None)?;
            self.inherit(&oid)?;
            self.refresh(&oid)?;
            Ok(oid)
        })
    }

    /// Copy the factory's own pages from earlier orders of the same sort: library, tools and journal (DESIGN 4.9).
    ///
    /// Oldest first, so the newest copy wins. Tests, requests, decisions and tripwires never come along, and nothing
    /// that holds a hidden item or a sealed item does. A file is copied only when its sha256 still matches.
    fn inherit(&self, oid: &str) -> Result<()> {
        let n = order_number(oid);
        let live = self.order_settings(oid)?.live();
        let mut earlier: Vec<OrderRow> = self
            .store
            .list_orders()?
            .into_iter()
            .filter(|o| order_number(&o.id) < n && Settings::from_value(&o.settings).live() == live)
            .collect();
        earlier.sort_by_key(|o| order_number(&o.id));
        let (mut library, mut tools, mut journal) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for old in &earlier {
            let src = old.id.as_str();
            let origin = json!({"order": src, "name": old.name, "process": old.form.get("process_candidates")});
            let mut hidden = IndexSet::new();
            for set in self.sealed_items(src)? {
                for item in set["items"].as_array().into_iter().flatten() {
                    hidden.extend(sealed_texts(item));
                }
            }
            for e in self.store.entries(src, "library", Find::default())? {
                if e.key.contains('/') {
                    continue; // a lab task's own numbers and summary: only a block's name has no slash
                }
                let files = files_of(&e.value);
                if !self.portable(src, &files, &hidden, &e.value) {
                    continue;
                }
                self.copy_files(src, oid, &files)?;
                let put = Put { rung: e.rung.as_deref(), unit: e.unit.as_deref(), ..Put::by("factory") };
                self.store.put_entry(oid, "library", &e.key, &copy_from(&e.value, &origin), put)?;
                library.insert(e.key.clone());
            }
            let blueprint_tools = self.blueprint.tool_names();
            for e in self.store.entries(src, "tools", Find::default())? {
                let v = &e.value;
                let path = v.get("path").and_then(Value::as_str).unwrap_or("");
                if v.get("status").and_then(Value::as_str) != Some("ready") || !path.starts_with("pages/") {
                    continue;
                }
                let sha = v.get("sha256").cloned().unwrap_or(Value::Null);
                let files = vec![json!({"path": path, "sha256": sha})];
                if !self.portable(src, &files, &hidden, v) {
                    continue;
                }
                self.copy_files(src, oid, &files)?;
                self.store.put_entry(oid, "tools", &e.key, &copy_from(v, &origin), Put::by("factory"))?;
                tools.insert(e.key.clone());
                if !blueprint_tools.contains(&e.key) {
                    self.join_tasks(src, oid, &e.key)?; // a tool the blueprint lacks joins its old users
                }
            }
            for e in self.store.entries(src, "journal", Find::default())? {
                let v = &e.value;
                let kind = v.get("kind").and_then(Value::as_str);
                if !matches!(kind, Some("case" | "finding")) || holds_sealed(py::dumps(v).as_bytes(), &hidden) {
                    continue;
                }
                let author = if self.blueprint.tasks.contains_key(&e.author) { e.author.as_str() } else { "factory" };
                self.store.put_entry(oid, "journal", &e.key, &copy_from(v, &origin), Put::by(author))?;
                journal.insert(e.key.clone());
            }
        }
        let mut parts = Vec::new();
        let counts = [(library.len(), "library block", "library blocks"), (tools.len(), "tool", "tools"),
                      (journal.len(), "journal entry", "journal entries")];
        for (count, one, many) in counts {
            if count > 0 {
                parts.push(format!("{count} {}", if count == 1 { one } else { many }));
            }
        }
        if !parts.is_empty() {
            let mut data = Map::new();
            for (key, set) in [("library", &library), ("tools", &tools), ("journal", &journal)] {
                if !set.is_empty() {
                    data.insert(key.into(), json!(set));
                }
            }
            let text = format!("Order {n} starts with {} from earlier orders.", joined(&parts));
            self.note_with(oid, "order", text, None, None, Value::Object(data))?;
        }
        Ok(())
    }

    /// True when every file still has its sha256 and holds no hidden item, and the value holds none either.
    fn portable(&self, src: &str, files: &[Value], hidden: &IndexSet<String>, value: &Value) -> bool {
        if holds_sealed(py::dumps(value).as_bytes(), hidden) {
            return false;
        }
        files.iter().all(|f| {
            let rel = f.get("path").map(py::str_of).unwrap_or_default();
            let path = self.runs_dir.join(src).join(rel);
            if !path.is_file() {
                return false;
            }
            let Ok(data) = std::fs::read(&path) else { return false };
            sha256_hex(&data) == f.get("sha256").and_then(Value::as_str).unwrap_or_default()
                && !holds_sealed(&data, hidden)
        })
    }

    /// Copy files to the same paths under another order's folder (their names are content-addressed).
    fn copy_files(&self, src: &str, order_id: &str, files: &[Value]) -> Result<()> {
        for f in files {
            let rel = f.get("path").map(py::str_of).unwrap_or_default();
            let dest = self.runs_dir.join(order_id).join(&rel);
            if dest.is_file() {
                continue;
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // copy beside the destination, then move it into place: a reader never sees a part-written file
            let tmp = dest.with_file_name(format!("{name}.tmp-{}-{}", std::process::id(), factory_core::util::token_hex(4)));
            let moved = std::fs::copy(self.runs_dir.join(src).join(&rel), &tmp).and_then(|_| std::fs::rename(&tmp, &dest));
            if let Err(e) = moved {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// A tool the blueprint lacks joins the tools of the new order's tasks that had it in the old order.
    fn join_tasks(&self, src: &str, oid: &str, tool: &str) -> Result<()> {
        let graph = self.graph(oid)?;
        for old in self.store.order_tasks(src)? {
            let Some(new) = graph.tasks.get(&old.id) else { continue };
            if old.tools.iter().any(|t| t == tool) && !new.tools.iter().any(|t| t == tool) {
                let mut joined = new.clone();
                joined.tools.push(tool.into());
                self.store.update_order_task(oid, &joined)?;
            }
        }
        self.forget_graph(oid);
        Ok(())
    }

    /// A person starts, pauses, resumes or parks an order.
    pub fn set_order_status(&self, order_id: &str, status: OrderStatus, note: &str) -> Result<()> {
        self.change(order_id, || {
            let order = self.order(order_id)?;
            if order.status == OrderStatus::Finished {
                return Err(Error::invalid("This order is finished. Its status cannot change."));
            }
            if status == OrderStatus::Finished {
                return Err(Error::invalid("An order finishes only when every task is done."));
            }
            let mut change = OrderUpdate { status: Some(status), ..Default::default() };
            if !note.is_empty() {
                change.note = Some(note.into());
            }
            if order.status == OrderStatus::Parked && status == OrderStatus::Running {
                self.lift_limits(order_id, &order.settings, &mut change)?;
            }
            self.kept.lock().holds.remove(order_id);
            self.store.update_order(order_id, change)?;
            self.mark(order_id);
            let mut msg = format!("The order is now {}.", status.as_str());
            if !note.is_empty() {
                msg.push(' ');
                msg.push_str(note);
            }
            self.note(order_id, "order", msg, None)?;
            Ok(())
        })
    }

    /// Resumed after the council parked it: fresh error and council counts, and every limit that was reached is doubled.
    fn lift_limits(&self, order_id: &str, stored: &Value, change: &mut OrderUpdate) -> Result<()> {
        for mut st in self.store.list_states(order_id)? {
            if st.councils != 0 || st.errors != 0 {
                // a person looked at it: fresh error and council counts
                st.councils = 0;
                st.errors = 0;
                self.store.save_state(&st)?;
            }
        }
        for (stage, fig) in self.stage_money(order_id)? {
            // at its stage's limit: double that too
            let Some(mut cap) = fig.cap.filter(|cap| fig.spent >= *cap) else { continue };
            while cap <= fig.spent {
                cap *= 2.0;
            }
            self.store.put_entry(order_id, "orders", &format!("stage-cap/{stage}"), &json!(cap), Put::by("person"))?;
        }
        let mut cap = Settings::from_value(stored).order_cap_usd;
        let spent = self.spent(order_id)?;
        if cap > 0.0 && spent >= cap {
            // resumed at its limit: double it past what is spent. Only that key of the stored record changes.
            while cap <= spent {
                cap *= 2.0;
            }
            let mut record = stored.clone();
            if let Some(map) = record.as_object_mut() {
                map.insert("order_cap_usd".into(), json!(cap));
            }
            change.settings = Some(record);
        }
        Ok(())
    }

    /// Replace an open order's settings. New runs use them; a finished order cannot change (DESIGN 5.5 F).
    pub fn update_order_settings(&self, order_id: &str, settings: &Settings) -> Result<()> {
        self.change(order_id, || {
            let order = self.order(order_id)?;
            if order.status == OrderStatus::Finished {
                return Err(Error::invalid("This order is finished. Its settings cannot change."));
            }
            let was_live = self.order_settings(order_id)?.live();
            let is_live = settings.live();
            if is_live != was_live && (!self.store.attempts(order_id, None)?.is_empty()
                || self.states(order_id)?.values().any(|st| st.result_version != 0))
            {
                // made-up results must never count as a chip, nor reach the library of live orders
                let (was, new) = (if was_live { "live" } else { "dry" }, if is_live { "live" } else { "dry" });
                return Err(Error::invalid(format!(
                    "This order already holds the work of a {was} run. Place a new order for a {new} run.")));
            }
            let change = OrderUpdate { settings: Some(settings.to_value()), ..Default::default() };
            self.store.update_order(order_id, change)?;
            self.kept.lock().holds.remove(order_id);
            self.refresh_all(order_id)?;
            self.note(order_id, "order", "The order's settings were changed. New runs use them.", None)?;
            Ok(())
        })
    }

    /// A person changes the order's form (the blueprint's "The order changes"). Returns the changed fields.
    ///
    /// Every posted make and lab task is made stale, and one at work restarts, since each read the old order. Person
    /// and outside tasks are left alone: their needs move only when something really changed (DESIGN 5.5 D).
    pub fn change_order(&self, order_id: &str, form: &Value) -> Result<Vec<String>> {
        check_text_fields(form)?;
        self.change(order_id, || {
            self.refresh(order_id)?;
            let order = self.order(order_id)?;
            if order.status == OrderStatus::Finished {
                return Err(Error::invalid("This order is finished. Place a new one."));
            }
            let mut states = self.states(order_id)?;
            if states.values().any(|st| st.lease.as_deref() == Some(FOUNDRY_LEASE)) {
                return Err(Error::invalid("The files are at the foundry. Record its answer first."));
            }
            let changed = changed_fields(Some(&order.form), Some(form));
            if changed.is_empty() {
                return Ok(Vec::new());
            }
            let name = match form.get("name") {
                Some(v) if py::truthy(v) => py::str_of(v),
                _ => format!("Order {}", order_number(order_id)),
            };
            self.store.put_entry(order_id, "orders", "order/form", form, Put::by("person"))?;
            let mut change = OrderUpdate { form: Some(form.clone()), ..Default::default() };
            if name != order.name {
                change.name = Some(name);
            }
            self.store.update_order(order_id, change)?;
            let graph = self.graph(order_id)?;
            let shown = |(f, old, new): &(String, Value, Value)| format!("{f} {} → {}", show(old), show(new));
            // a name or a note asks for nothing new
            let asked: Vec<String> = changed.iter().filter(|(f, _, _)| f != "name" && f != "notes").map(shown).collect();
            let why = sent_back(&format!("The order changed: {}.", asked.join(", ")), "Set again what follows from it.");
            for (tid, d) in &graph.tasks {
                let Some(st) = states.get_mut(tid) else { return Err(Error::not_found(tid)) };
                if d.kind != "make" && d.kind != "lab" {
                    continue;
                }
                // its card says "Redo: The order changes.": an old result that still fits the new order is not enough. A
                // target of 99% also passes an order that asks for 95% (PILOT-LOG.md, F21)
                if !asked.is_empty() && d.redo.as_deref().is_some_and(|r| r.contains(ORDER_CHANGES)) && self.reopen_one(order_id, st, &why)? {
                    continue;
                }
                if st.result_version >= 1 {
                    st.stale = true;
                }
                if st.status == Status::Active {
                    st.restart = true;
                }
                if st.result_version >= 1 || st.status == Status::Active {
                    self.store.save_state(st)?;
                }
            }
            self.mark(order_id);
            let moved: Vec<String> = changed.iter().map(shown).collect();
            let names: Vec<String> = changed.iter().map(|(f, _, _)| f.clone()).collect();
            let text = format!("A person changed the order: {}. Every result is tested again on it.", moved.join(", "));
            self.note_with(order_id, "order", text, None, None, json!({"changed": names}))?;
            self.refresh(order_id)?;
            Ok(names)
        })
    }

    /// The owner sends one finished task back, with the reason. It is made again, not only tested again, and its maker and
    /// its checker read the reason. What stands on it follows by itself when its numbers move.
    pub fn send_back(&self, order_id: &str, task_id: &str, reason: &str) -> Result<()> {
        let reason = py::strip(reason);
        if reason.is_empty() {
            return Err(Error::invalid("Say why the task has to be done again."));
        }
        self.change(order_id, || {
            self.refresh(order_id)?;
            if self.order(order_id)?.status == OrderStatus::Finished {
                return Err(Error::invalid("This order is finished. Place a new one."));
            }
            if self.states(order_id)?.values().any(|st| st.lease.as_deref() == Some(FOUNDRY_LEASE)) {
                return Err(Error::invalid("The files are at the foundry. Record its answer first."));
            }
            let kind = self.task_def(order_id, task_id)?.kind;
            let mut st = self.store.get_state(order_id, task_id)?;
            if (kind != "make" && kind != "lab") || !self.reopen_one(order_id, &mut st, &sent_back(reason, ""))? {
                return Err(Error::invalid(format!("{task_id} has no result yet that could be sent back.")));
            }
            self.mark(order_id);
            self.note_with(order_id, "stale", format!("A person sent {task_id} back: {reason}"), Some(task_id), None, json!({}))?;
            self.refresh(order_id)?;
            Ok(())
        })
    }

    pub fn orders(&self) -> Result<Vec<OrderRow>> {
        let _lock = self.store.lock();
        self.store.list_orders()
    }

    pub fn running_orders(&self) -> Result<Vec<String>> {
        let _lock = self.store.lock();
        let running = self.store.list_orders()?.into_iter().filter(|o| o.status == OrderStatus::Running);
        Ok(running.map(|o| o.id).collect())
    }

    pub fn open_orders(&self) -> Result<Vec<String>> {
        let _lock = self.store.lock();
        let open = self.store.list_orders()?.into_iter()
            .filter(|o| matches!(o.status, OrderStatus::Running | OrderStatus::Paused));
        Ok(open.map(|o| o.id).collect())
    }

    pub fn order_settings(&self, order_id: &str) -> Result<Settings> {
        let _lock = self.store.lock();
        Ok(Settings::from_value(&self.order(order_id)?.settings))
    }

    /// The factory's settings for orders placed from now on; stored.
    pub fn update_settings(&self, settings: &Settings) -> Result<()> {
        let _lock = self.store.lock();
        *self.settings.lock() = settings.clone();
        self.store.put_settings(&settings.to_value())?;
        // settings may change lease rules: every order gets a full refresh next time
        self.kept.lock().next_expiry.clear();
        Ok(())
    }

    /// What the order has spent over all its runs (the sum of every task's spent_total_usd).
    pub fn spent(&self, order_id: &str) -> Result<f64> {
        let _lock = self.store.lock();
        Ok(py::sum(self.states(order_id)?.values().map(|st| st.spent_total_usd)))
    }

    /// Per stage: spend over all runs of its tasks, and the cap (DESIGN 5.5 cost schedule).
    ///
    /// The cap is the newest spend_cap_<stage>_usd a task posted, or a cap that "more budget" raised, when that is
    /// higher. A cap that is not a number above 0 does not count.
    pub fn stage_money(&self, order_id: &str) -> Result<IndexMap<String, StageMoney>> {
        let _lock = self.store.lock();
        let graph = self.graph(order_id)?;
        let states = self.states(order_id)?;
        let caps = self.stage_caps(order_id)?;
        let mut out: IndexMap<String, StageMoney> = IndexMap::new();
        for (tid, d) in &graph.tasks {
            let st = states.get(tid).ok_or_else(|| Error::not_found(tid))?;
            out.entry(d.stage.clone()).or_default().spent += st.spent_total_usd;
        }
        for (stage, fig) in out.iter_mut() {
            let raised = self.store.latest(order_id, "orders", &format!("stage-cap/{stage}"))?;
            let raised = raised.and_then(|e| e.value.as_f64());
            let values = caps.get(stage).copied().into_iter().chain(raised);
            fig.cap = values.filter(|v| *v > 0.0).reduce(f64::max);
        }
        Ok(out)
    }

    /// The smaller of the task's cap minus its spend and its stage's cap minus the stage's spend (DESIGN 5.5).
    pub fn money_left(&self, order_id: &str, task_id: &str) -> Result<f64> {
        let _lock = self.store.lock();
        let st = self.store.get_state(order_id, task_id)?;
        let left = st.cap_usd - st.spent_usd;
        Ok(self.stage_rest(order_id, task_id)?.map_or(left, |rest| left.min(rest)))
    }

    /// What the task's stage may still spend, when the stage has a cap.
    pub(crate) fn stage_rest(&self, order_id: &str, task_id: &str) -> Result<Option<f64>> {
        let stage = self.stage_of(order_id, task_id)?;
        let fig = self.stage_money(order_id)?.get(&stage).copied().ok_or_else(|| Error::not_found(&stage))?;
        Ok(fig.cap.map(|cap| cap - fig.spent))
    }

    /// The newest spend cap each stage was given by a task's post, from numbers named spend_cap_<stage>_usd.
    fn stage_caps(&self, order_id: &str) -> Result<IndexMap<String, f64>> {
        // stage -> (the entry, its cap)
        let mut found: IndexMap<String, (Entry, f64)> = IndexMap::new();
        let graph = self.graph(order_id)?;
        for (tid, d) in &graph.tasks {
            let Some(home) = default_page(d) else { continue };
            let prefix = format!("{tid}/spend_cap_");
            let find = Find { prefix: Some(&prefix), ..Default::default() };
            for e in self.store.entries(order_id, home, find)? {
                let Some(name) = e.key.strip_prefix(&format!("{tid}/")) else { continue };
                if !(name.starts_with("spend_cap_") && name.ends_with("_usd")) {
                    continue;
                }
                let stage = name.get(10..name.len().saturating_sub(4)).unwrap_or("");
                let Some(cap) = e.value.as_f64().filter(|v| *v > 0.0) else { continue };
                if found.get(stage).is_none_or(|(b, _)| e.newer_than(b)) {
                    found.insert(stage.to_string(), (e, cap));
                }
            }
        }
        Ok(found.into_iter().map(|(stage, (_, cap))| (stage, cap)).collect())
    }

    /// "More budget" for a task raises its stage's cap too: to the larger of twice the cap, and the stage's spend
    /// plus the task's new cap. A stage without a cap is left alone.
    pub(crate) fn raise_stage_cap(&self, order_id: &str, task_id: &str, task_cap: f64) -> Result<()> {
        let stage = self.stage_of(order_id, task_id)?;
        let fig = self.stage_money(order_id)?.get(&stage).copied().ok_or_else(|| Error::not_found(&stage))?;
        let Some(cap) = fig.cap else { return Ok(()) };
        let value = (2.0 * cap).max(fig.spent + task_cap);
        self.store.put_entry(order_id, "orders", &format!("stage-cap/{stage}"), &json!(value), Put::by("council"))?;
        Ok(())
    }

    /// The stage a task belongs to in this order.
    fn stage_of(&self, order_id: &str, task_id: &str) -> Result<String> {
        let graph = self.graph(order_id)?;
        Ok(task_of(&graph, task_id)?.stage.clone())
    }
}
