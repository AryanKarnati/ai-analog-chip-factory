//! What every part of the engine uses: reads, small texts, stored files, the status rule and `refresh`.

use crate::{Engine, Kept};
use factory_core::blueprint::Graph;
use factory_core::contracts::{
    Event, FOUNDRY_LEASE, NAME_RE, OrderRow, OrderStatus, RESERVED_NAMES, Status, Step, TaskDef, TaskState,
};
use factory_core::store::OrderUpdate;
use factory_core::util::{now, realpath, sha256_hex};
use factory_core::{Error, Result, py};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};

pub(crate) use factory_core::contracts::NO_QUORUM;
/// A hold with no known retry time: first wait, then doubling.
pub(crate) const HOLD_FIRST_S: f64 = 60.0;
pub(crate) const HOLD_MAX_S: f64 = 900.0;
/// A task may have this many lab tasks from its requests. Real agents ask again in other words each time they run, and
/// each lab task that lands makes the task run again, so without a limit the work never ends.
pub(crate) const LABS_PER_TASK: usize = 4;
pub(crate) const SEAL_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Shorter texts are too common to say where they came from.
const SEALED_MIN_CHARS: usize = 20;
/// Stored, but never a move (DESIGN 5.5 D).
pub(crate) const NEVER_MOVES: [&str; 6] = ["summary", "notes", "open", "case", "decision", "bands"];
/// A number's rung can only go up this chain (DESIGN 5.5 Library).
pub(crate) const RUNG_CHAIN: [&str; 4] = ["guess", "model", "spice", "layout"];
/// A task whose redo says so runs again when a tool or the process kit changes.
pub(crate) const TOOL_REDO: &str = "tool version changes";
/// On the tools page, but not a tool: what this computer runs (DESIGN 7.4).
pub(crate) const MACHINE_KEY: &str = "machine/versions";
/// A measured estimate may reopen its task this often per order, then it is a finding.
pub(crate) const BAND_CHECK_LIMIT: i64 = 3;
/// A value in a message is cut to this many characters.
const SHOW_MAX: usize = 60;

fn step_for(status: Status) -> Step {
    match status {
        Status::Blocked => Step::Locked,
        Status::Ready | Status::Active => Step::Ready,
        Status::Person => Step::Sign,
        Status::Done => Step::Done,
    }
}

/// Titles that differ only in capitals, spaces or punctuation are the same request. Keeps letters and digits, as Python's
/// `isalnum` does: combining marks are not letters here.
pub(crate) fn title_key(title: &str) -> String {
    static WORD: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}]$").expect("a fixed pattern"));
    let mut buf = [0u8; 4];
    title.to_lowercase().chars().filter(|c| WORD.is_match(c.encode_utf8(&mut buf))).collect()
}

/// The number in a request key: Q-24 is 24. Requests are numbered in the order they were made.
pub(crate) fn request_number(key: &str) -> i64 {
    key.get(2..).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// The number in an order id: order-3 is 3.
pub(crate) fn order_number(order_id: &str) -> i64 {
    order_id.rsplit_once('-').and_then(|(_, n)| n.parse().ok()).unwrap_or(0)
}

/// DONE for an input: posted, not stale, not active.
pub(crate) fn is_done(st: &TaskState) -> bool {
    st.result_version >= 1 && !st.stale && st.status != Status::Active
}

/// The texts by which a sealed item can be recognised: every string in it of SEALED_MIN_CHARS or more.
pub fn sealed_texts(item: &Value) -> IndexSet<String> {
    let mut found = IndexSet::new();
    collect_texts(item, &mut found);
    found
}

fn collect_texts(item: &Value, found: &mut IndexSet<String>) {
    match item {
        Value::String(s) => {
            let text = s.trim();
            if text.chars().count() >= SEALED_MIN_CHARS {
                found.insert(text.to_string());
            }
        }
        Value::Array(parts) => parts.iter().for_each(|p| collect_texts(p, found)),
        Value::Object(parts) => parts.values().for_each(|p| collect_texts(p, found)),
        _ => {}
    }
}

/// How a text can stand in a file: as plain UTF-8, or as JSON writes it (escaped).
pub fn byte_forms(text: &str) -> IndexSet<Vec<u8>> {
    let value = Value::from(text);
    let inner = |s: String| s.as_bytes()[1..s.len() - 1].to_vec();      // without the quotes JSON puts around it
    IndexSet::from([text.as_bytes().to_vec(), inner(py::dumps(&value)), inner(py::dumps_text(&value))])
}

/// True when the bytes hold one of the texts in any of its byte forms. One search for all of them at once.
pub fn holds_sealed<'a>(data: &[u8], texts: impl IntoIterator<Item = &'a String>) -> bool {
    let forms: Vec<Vec<u8>> = texts.into_iter().flat_map(|t| byte_forms(t)).collect();
    if forms.is_empty() {
        return false;
    }
    if forms.iter().any(|form| form.is_empty()) {
        return true;
    }
    aho_corasick::AhoCorasick::new(&forms).is_ok_and(|search| search.is_match(data))
}

/// Whether `part` occurs in `data` (Python's `part in data`).
pub fn contains(data: &[u8], part: &[u8]) -> bool {
    part.is_empty() || memchr::memmem::find(data, part).is_some()
}

/// A form as one level of keys: {"targets": {"tokens_per_s": 1}} becomes {"targets.tokens_per_s": 1}.
fn flat(form: &Value, prefix: &str, out: &mut Map<String, Value>) {
    for (k, v) in form.as_object().into_iter().flatten() {
        match v {
            Value::Object(inner) if !inner.is_empty() => flat(v, &format!("{prefix}{k}."), out),
            _ => {
                out.insert(format!("{prefix}{k}"), v.clone());
            }
        }
    }
}

/// The fields that differ between two forms, sorted: (name, old value, new value). A missing field is null.
pub(crate) fn changed_fields(old: Option<&Value>, new: Option<&Value>) -> Vec<(String, Value, Value)> {
    let read = |form: Option<&Value>| {
        let mut out = Map::new();
        flat(form.unwrap_or(&Value::Null), "", &mut out);
        out
    };
    let (was, is) = (read(old), read(new));
    let mut names: Vec<&String> = was.keys().chain(is.keys().filter(|k| !was.contains_key(*k))).collect();
    names.sort();
    names
        .into_iter()
        .map(|k| (k.clone(), was.get(k).cloned().unwrap_or_default(), is.get(k).cloned().unwrap_or_default()))
        .filter(|(_, a, b)| !same(a, b))
        .collect()
}

/// Python's `==` for JSON values: 1 and 1.0 are equal.
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        // as in Python, true is 1 and false is 0
        _ => match (as_number(a), as_number(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// A number, or true and false as 1 and 0 (Python counts them as numbers).
fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// A value as a message shows it: none for nothing, cut to SHOW_MAX characters.
pub(crate) fn show(value: &Value) -> String {
    let text = match value {
        Value::Null => return "none".into(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => s.clone(),
        other => py::dumps_with(other, py::Style { sort_keys: true, ..Default::default() }),
    };
    if text.chars().count() <= SHOW_MAX { text } else { format!("{}…", py::head(&text, SHOW_MAX - 1)) }
}

/// 'flow-check runs again.' for one task, 'a and b run again.' for two or more.
pub(crate) fn runs_again(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{one} runs again."),
        [first @ .., last] => format!("{} and {last} run again.", first.join(", ")),
    }
}

/// 'a', 'a and b', 'a, b and c'.
pub(crate) fn joined(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// A whole or broken number, never true or false.
pub(crate) fn is_num(value: &Value) -> bool {
    value.is_number()
}

/// Where an unnamed number goes: orders if the task writes it, else its first page (None: no pages).
pub(crate) fn default_page(d: &TaskDef) -> Option<&str> {
    if d.writes_to("orders") { Some("orders") } else { d.writes.first().map(String::as_str) }
}

/// Why a number's or a library block's name is refused, or None if it may be used (DESIGN §5.4, §5.5 X).
pub(crate) fn name_error(name: &str) -> Option<&'static str> {
    if RESERVED_NAMES.contains(&name) {
        return Some("the factory keeps for itself");
    }
    if NAME_RE.is_match(name) && !name.ends_with('\n') { None } else { Some("that is not allowed") }
}

/// The task of a graph, or NotFound with its name.
pub(crate) fn task_of<'g>(graph: &'g Graph, task_id: &str) -> Result<&'g TaskDef> {
    graph.tasks.get(task_id).ok_or_else(|| Error::not_found(task_id))
}

/// needs, then uses and extra uses: every task whose version this task stands on.
pub(crate) fn deps(graph: &Graph, task_id: &str) -> Result<Vec<String>> {
    let mut out = task_of(graph, task_id)?.needs.clone();
    for u in graph.uses_of(task_id) {
        if !out.contains(u) {
            out.push(u.clone());
        }
    }
    Ok(out)
}

/// The tasks upstream that have not posted yet, or are being redone (DESIGN §5.5 T).
pub(crate) fn moving(graph: &Graph, states: &IndexMap<String, TaskState>, task_id: &str) -> Vec<String> {
    graph.before(task_id).iter().filter(|n| !states.get(*n).is_some_and(is_done)).cloned().collect()
}

/// A file under approach_dir, or None if it is missing or escapes the folder (also through a link).
pub(crate) fn inside(approach_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    place_inside(approach_dir, name).filter(|(path, _)| path.is_file()).map(|(path, _)| path)
}

/// The folder `name` under the approach folder, but never the approach folder itself: that one holds the inputs too.
pub(crate) fn folder_inside(approach_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    place_inside(approach_dir, name).filter(|(path, base)| path != base && path.is_dir()).map(|(path, _)| path)
}

/// Where `name` really is, and the approach folder it is under; None when it leads outside.
fn place_inside(approach_dir: Option<&Path>, name: &str) -> Option<(PathBuf, PathBuf)> {
    let base = realpath(approach_dir.filter(|_| !name.is_empty())?);
    if Path::new(name).components().any(|c| matches!(c, Component::Prefix(_))) {
        return None;
    }
    let path = realpath(&base.join(name));
    path.starts_with(&base).then_some((path, base))
}

impl Engine {
    pub(crate) fn order(&self, order_id: &str) -> Result<OrderRow> {
        self.store.get_order(order_id)?.ok_or_else(|| Error::not_found(order_id))
    }

    pub(crate) fn states(&self, order_id: &str) -> Result<IndexMap<String, TaskState>> {
        Ok(self.store.list_states(order_id)?.into_iter().map(|s| (s.task_id.clone(), s)).collect())
    }

    pub(crate) fn current_versions(&self, order_id: &str, task_id: &str) -> Result<IndexMap<String, i64>> {
        let states = self.states(order_id)?;
        deps(&*self.graph(order_id)?, task_id)?
            .into_iter()
            .map(|dep| match states.get(&dep) {
                Some(st) => Ok((dep, st.result_version)),
                None => Err(Error::NotFound(dep)),
            })
            .collect()
    }

    pub(crate) fn require_lease(&self, order_id: &str, task_id: &str, loop_id: &str) -> Result<()> {
        let st = self.store.get_state(order_id, task_id)?;
        if st.status == Status::Active && st.lease.as_deref() == Some(loop_id) {
            return Ok(());
        }
        Err(Error::LeaseLost(format!("{loop_id} no longer holds {task_id}.")))
    }

    /// One line of the order's log. task None: a line about the whole order.
    pub(crate) fn note(&self, order_id: &str, kind: &str, message: impl Into<String>, task_id: Option<&str>) -> Result<i64> {
        self.note_with(order_id, kind, message, task_id, None, json!({}))
    }

    /// `note` with the loop and the data of the line.
    pub(crate) fn note_with(&self, order_id: &str, kind: &str, message: impl Into<String>, task_id: Option<&str>,
                            loop_id: Option<&str>, data: Value) -> Result<i64> {
        self.store.add_event(&Event {
            task_id: task_id.map(Into::into),
            loop_id: loop_id.map(Into::into),
            data,
            ..Event::new(order_id, kind, message)
        })
    }

    /// A line for the order's log from outside the engine (the task loop, the server).
    pub fn log(&self, order_id: &str, kind: &str, message: &str, task_id: Option<&str>, loop_id: Option<&str>) -> Result<i64> {
        self.note_with(order_id, kind, message, task_id, loop_id, json!({}))
    }

    /// A state of this order changed in a way refresh must see: the next refresh does a full pass.
    pub(crate) fn mark(&self, order_id: &str) {
        self.kept.lock().dirty.insert(order_id.into());
    }

    /// Writes that belong together: all of them or none (`Store::transaction`, which holds the lock). When they are undone,
    /// what the engine keeps in memory about the order is worked out again.
    pub(crate) fn change<T>(&self, order_id: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
        // held across the undo and the forget, so nobody sees the kept graph in between
        let _lock = self.store.lock();
        let done = self.store.transaction(work);
        if done.is_err() {
            self.forget_graph(order_id);
            self.mark(order_id);
        }
        done
    }

    /// The order's tasks or links changed: its graph is made again when it is needed.
    pub(crate) fn forget_graph(&self, order_id: &str) {
        self.kept.lock().graphs.remove(order_id);
    }

    /// The page that holds a task's summary and artifacts (orders if it writes orders, else its first page).
    pub fn home_page(&self, order_id: &str, task_id: &str) -> Result<Option<String>> {
        Ok(default_page(&self.task_def(order_id, task_id)?).map(Into::into))
    }

    /// The status rule (DESIGN §4.1). ACTIVE is kept as is; everything else is decided here.
    fn derive(task_id: &str, graph: &Graph, states: &IndexMap<String, TaskState>) -> Result<Status> {
        let d = task_of(graph, task_id)?;
        let st = states.get(task_id).ok_or_else(|| Error::not_found(task_id))?;
        if st.status == Status::Active {
            return Ok(Status::Active);
        }
        let current = st.result_version >= 1 && !st.stale;
        if d.kind == "person" && current {
            return Ok(Status::Done);
        }
        if d.kind == "person" || d.kind == "outside" {
            // neither can be taken back: both wait until all before them holds still
            return Ok(if !moving(graph, states, task_id).is_empty() {
                Status::Blocked
            } else if d.kind == "person" {
                Status::Person
            } else if current {
                Status::Done
            } else {
                Status::Ready
            });
        }
        if current {
            return Ok(Status::Done);
        }
        let posted = |n: &String| states.get(n).is_some_and(|s| s.result_version >= 1);
        Ok(if st.result_version == 0 && !d.needs.iter().all(posted) { Status::Blocked } else { Status::Ready })
    }

    /// True when nothing upstream of the task is changing. Asked right before files go to the foundry.
    pub fn holds_still(&self, order_id: &str, task_id: &str) -> Result<bool> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let states = self.states(order_id)?;
        let st = states.get(task_id).ok_or_else(|| Error::not_found(task_id))?;
        Ok(!st.restart && moving(&*self.graph(order_id)?, &states, task_id).is_empty())
    }

    /// Copies a file to its content-addressed place. Returns (path under runs/<order>, sha256, bytes).
    pub(crate) fn stash(&self, order_id: &str, folder: &str, src: &Path) -> Result<(String, String, u64)> {
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.stash_bytes(order_id, folder, &name, &std::fs::read(src)?)
    }

    /// Writes bytes to their content-addressed place under runs/<order>. Returns (path, sha256, bytes).
    pub(crate) fn stash_bytes(&self, order_id: &str, folder: &str, name: &str, data: &[u8]) -> Result<(String, String, u64)> {
        let sha = sha256_hex(data);
        let rel = format!("pages/{folder}/{}/{name}", &sha[..16]);
        let dest = self.runs_dir.join(order_id).join(&rel);
        let there = dest.metadata().is_ok_and(|m| m.is_file() && m.len() == data.len() as u64);
        if !there {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // write beside the destination, then move it into place: a reader never sees a part-written file
            let tmp = dest.with_file_name(format!("{name}.tmp-{}-{}", std::process::id(), factory_core::util::token_hex(4)));
            if let Err(e) = std::fs::write(&tmp, data).and_then(|()| std::fs::rename(&tmp, &dest)) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
        Ok((rel, sha, data.len() as u64))
    }

    // ───────────────────────── graph and reads ─────────────────────────

    pub fn task_def(&self, order_id: &str, task_id: &str) -> Result<TaskDef> {
        task_of(&*self.graph(order_id)?, task_id).cloned()
    }

    pub fn task_defs(&self, order_id: &str) -> Result<IndexMap<String, TaskDef>> {
        Ok(self.graph(order_id)?.tasks.clone())
    }

    pub fn state(&self, order_id: &str, task_id: &str) -> Result<TaskState> {
        self.store.get_state(order_id, task_id)
    }

    /// The order's graph, kept until a task is added or extra uses change.
    pub fn graph(&self, order_id: &str) -> Result<Arc<Graph>> {
        let _lock = self.store.lock();
        if let Some(g) = self.kept.lock().graphs.get(order_id) {
            return Ok(g.clone());
        }
        self.order(order_id)?;
        let extra = self.store.list_states(order_id)?.into_iter().filter(|s| !s.extra_uses.is_empty())
            .map(|s| (s.task_id, s.extra_uses)).collect();
        let g = Arc::new(Graph::new(&self.store.order_tasks(order_id)?, &self.blueprint.stage_order, &extra)?);
        self.kept.lock().graphs.insert(order_id.into(), g.clone());
        Ok(g)
    }

    /// Expires loop leases, derives every status, logs the unlocks, and checks the finish line.
    ///
    /// Cheap when nothing changed: a full pass runs only if the order is dirty, has never had one, or its earliest lease
    /// expiry has passed. `refresh_all` always runs the full pass.
    pub fn refresh(&self, order_id: &str) -> Result<()> {
        let _lock = self.store.lock();
        self.see_others()?;
        if self.is_fresh(order_id) { Ok(()) } else { self.refresh_all(order_id) }
    }

    /// When another program wrote to the database, what is kept in memory about the orders is worked out again.
    fn see_others(&self) -> Result<()> {
        let now = self.store.stamp()?.others;
        let mut kept = self.kept.lock();
        if kept.others.replace(now).is_some_and(|before| before != now) {
            kept.graphs.clear();
            kept.next_expiry.clear();
        }
        Ok(())
    }

    fn is_fresh(&self, order_id: &str) -> bool {
        let kept = self.kept.lock();
        let Kept { dirty, next_expiry, .. } = &*kept;
        !dirty.contains(order_id) && next_expiry.get(order_id).is_some_and(|next| next.is_none_or(|t| now() < t))
    }

    /// `refresh` with the full pass, whatever changed.
    pub fn refresh_all(&self, order_id: &str) -> Result<()> {
        self.change(order_id, || self.full_pass(order_id))
    }

    fn full_pass(&self, order_id: &str) -> Result<()> {
        self.kept.lock().dirty.remove(order_id);
        let order = self.order(order_id)?;
        let graph = self.graph(order_id)?;
        let mut states = self.states(order_id)?;
        let time = now();
        for tid in graph.tasks.keys() {
            let Some(st) = states.get_mut(tid) else { return Err(Error::not_found(tid)) };
            let Some(loop_id) = loop_lease(st).map(String::from) else { continue };
            if st.lease_expires.is_some_and(|t| t < time) {
                (st.lease, st.lease_expires, st.progress) = (None, None, None);
                (st.status, st.step) = (Status::Ready, Step::Ready);
                st.last_outcome = Some("expired".into());
                self.store.save_state(st)?;
                let text = format!("The lease on {tid} ran out. Another loop will take it.");
                self.note_with(order_id, "lease", text, Some(tid), Some(&loop_id), json!({}))?;
            }
        }
        for tid in graph.tasks.keys() {
            let owed = states.get(tid).is_some_and(|st| st.sit_owed && is_done(st)) && moving(&graph, &states, tid).is_empty();
            if let Some(st) = states.get_mut(tid).filter(|_| owed) {
                (st.sit_owed, st.stale) = (false, true);
                self.store.save_state(st)?;
                self.note(order_id, "stale", format!("What the council of {tid} named has been done again. {tid} is tested \
                                                      again, and its council sits again."), Some(tid))?;
            }
        }
        for tid in graph.tasks.keys() {
            let new = Engine::derive(tid, &graph, &states)?;
            let Some(st) = states.get_mut(tid).filter(|st| st.status != new) else { continue };
            let old = std::mem::replace(&mut st.status, new);
            st.step = step_for(new);
            self.store.save_state(st)?;
            match (old, new) {
                (Status::Blocked, Status::Ready) => {
                    self.note(order_id, "unlock", format!("{tid} is ready: everything it needs is on the pages."), Some(tid))?;
                }
                (Status::Blocked, Status::Person) => {
                    self.note(order_id, "person", format!("{tid} is waiting for a person."), Some(tid))?;
                }
                _ => {}
            }
        }
        if order.status != OrderStatus::Finished && states.values().all(is_done) {
            let change = OrderUpdate { status: Some(OrderStatus::Finished), finished_at: Some(Some(now())), ..Default::default() };
            self.store.update_order(order_id, change)?;
            self.note(order_id, "finish", self.finish_text(order_id)?, None)?;
        }
        let next = states.values().filter(|st| loop_lease(st).is_some()).filter_map(|st| st.lease_expires).reduce(f64::min);
        self.kept.lock().next_expiry.insert(order_id.into(), next);
        Ok(())
    }

    /// The sentence that ends an order. It says only what the finish proves (DESIGN 4.1, the foundry kinds).
    pub(crate) fn finish_text(&self, order_id: &str) -> Result<String> {
        let n = order_number(order_id);
        let settings = self.order_settings(order_id)?;
        if !settings.live() {
            return Ok(format!("Dry run finished: every task of order {n} is done and the simulated foundry accepted its files. \
                               No chip was designed: the files are placeholders."));
        }
        Ok(match settings.foundry.as_str() {
            "dryrun" => format!("Every task of order {n} is done. The foundry was simulated, so nobody has checked or accepted \
                                 these files yet."),
            "local-precheck" => format!("Every task of order {n} is done. The precheck on this computer passed the signed files, \
                                         but no foundry has seen them yet."),
            _ => py::str_of(&self.blueprint.raw["meta"]["finished"]).replace("order 1", &format!("order {n}")),
        })
    }

    pub fn ready_list(&self, order_id: &str) -> Result<Vec<String>> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let states = self.states(order_id)?;
        let ready = |tid: &&String| states.get(*tid).is_some_and(|st| st.status == Status::Ready);
        Ok(self.graph(order_id)?.rank.iter().filter(ready).cloned().collect())
    }
}

/// The loop that holds an active task: never the foundry.
pub(crate) fn loop_lease(st: &TaskState) -> Option<&str> {
    st.lease.as_deref().filter(|l| st.status == Status::Active && *l != FOUNDRY_LEASE)
}

#[cfg(test)]
#[path = "core_tests.rs"]
mod tests;
