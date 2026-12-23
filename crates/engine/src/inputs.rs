//! What a task reads, and what moved since its last post.

use crate::Engine;
use crate::core::{NEVER_MOVES, changed_fields, default_page, deps, is_num, same, task_of};
use factory_core::contracts::{Attempt, Entry, InputsInfo, PAGES, RESERVED_NAMES, RUNGS, TaskDef, TaskState};
use factory_core::store::Find;
use factory_core::{Error, Result};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

impl Engine {
    /// The versions a task stands on, and the readable entries on its pages (DESIGN §4.4, 5.5 N).
    pub fn inputs_for(&self, order_id: &str, task_id: &str) -> Result<InputsInfo> {
        let _lock = self.store.lock();
        let graph = self.graph(order_id)?;
        let d = task_of(&graph, task_id)?;
        let states = self.states(order_id)?;
        let deps = deps(&graph, task_id)?;
        let mut versions = IndexMap::new();
        for dep in &deps {
            versions.insert(dep.clone(), state_of(&states, dep)?.result_version);
        }
        let mut guessed = vec![];
        for u in graph.uses_of(task_id) {
            if state_of(&states, u)?.result_version < 1 {
                guessed.push(u.clone());
            }
        }
        let mut found = Found::default();
        if let Some(form) = self.store.latest(order_id, "orders", "order/form")? {
            found.add(vec![form]);
        }
        for page in read_pages(d) {
            // every visible entry a dependency wrote, on any page
            for dep in &deps {
                found.add(self.store.entries(order_id, page, Find { author: Some(dep.as_str()), ..Default::default() })?);
            }
        }
        // a dependency's result: its summary and files, from its home page
        for dep in &deps {
            let Some(home) = default_page(task_of(&graph, dep)?) else { continue };
            for name in ["summary", "artifacts"] {
                if let Some(e) = self.store.latest(order_id, home, &format!("{dep}/{name}"))? {
                    found.add(vec![e]);
                }
            }
        }
        if d.reads_from("library") {
            found.add(self.store.entries(order_id, "library", Find::default())?);
        }
        if d.reads_from("requests") {
            found.add(self.store.entries(order_id, "requests", Find::default())?);
        }
        found.add(self.store.entries(order_id, "journal", Find { author: Some(task_id), ..Default::default() })?);
        let own_prefix = format!("{task_id}/");
        found.add(self.store.entries(order_id, "tests", Find { prefix: Some(&own_prefix), ..Default::default() })?);
        if d.reads_from("tests") {
            found.add(self.store.entries(order_id, "tests", Find { prefix: Some("rung-gap/"), ..Default::default() })?);
        }
        if d.reads_from("journal") && d.kind == "lab" {
            // a lab task reads what the order has learnt
            let mut notes: Vec<Entry> = self
                .store
                .entries(order_id, "journal", Find::default())?
                .into_iter()
                .filter(|e| matches!(e.value.get("kind").and_then(Value::as_str), Some("finding" | "council" | "tripwire")))
                .collect();
            notes.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
            let from = notes.len().saturating_sub(200);
            found.add(notes.split_off(from));
        }
        Ok(InputsInfo { versions, entries: found.entries, guessed })
    }

    /// [{"page","key","version"}] of everything the task reads.
    pub(crate) fn provenance(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> {
        Ok(self
            .inputs_for(order_id, task_id)?
            .entries
            .iter()
            .map(|e| json!({"page": e.page, "key": e.key, "version": e.version}))
            .collect())
    }

    /// What moved since the task's last post, why it was reopened, and what that post made (DESIGN 5.5 D and V).
    pub fn rerun_context(&self, order_id: &str, task_id: &str) -> Result<Option<Value>> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let st = self.store.get_state(order_id, task_id)?;
        if st.result_version < 1 {
            return Ok(None);
        }
        let graph = self.graph(order_id)?;
        let d = task_of(&graph, task_id)?;
        let deps = deps(&graph, task_id)?;
        let home = default_page(d);
        let mut moved: Vec<Value> = vec![];
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for p in self.own_provenance(order_id, task_id)? {
            let (page, key, version) = input_parts(&p);
            seen.insert((page.clone(), key.clone()));
            if page == "journal" || never_moves(&key) {
                continue;
            }
            let Some(cur) = self.store.latest(order_id, &page, &key)? else { continue };
            if Some(cur.version) == version || cur.author == task_id {
                continue;
            }
            let old = self
                .store
                .history(order_id, &page, &key, false)?
                .into_iter()
                .find(|e| Some(e.version) == version)
                .map_or(Value::Null, |e| e.value);
            if key == "order/form" {
                // only the fields that changed, not the two whole forms
                let diff = changed_fields(Some(&old), Some(&cur.value));
                let mut was = Map::new();
                let mut is = Map::new();
                for (f, o, n) in diff {
                    was.insert(f.clone(), o);
                    is.insert(f, n);
                }
                moved.push(json!({"task": cur.author, "key": key, "old": was, "new": is, "unit": null}));
            } else if is_artifacts_key(&key) {
                if let Some(item) = files_moved(Some(&old), &cur.value) {
                    moved.push(moved_item(&cur.author, &key, item));
                }
            } else if !same(&cur.value, &old) {
                moved.push(json!({"task": cur.author, "key": key, "old": old, "new": cur.value, "unit": cur.unit}));
            }
        }
        // dependency entries that did not exist at the last post
        for page in read_pages(d) {
            let from: &[String] = if page == "journal" { &[] } else { &deps };
            for dep in from {
                for e in self.store.entries(order_id, page, Find { author: Some(dep.as_str()), ..Default::default() })? {
                    if seen.contains(&(page.to_string(), e.key.clone())) || never_moves(&e.key) {
                        continue;
                    }
                    if is_artifacts_key(&e.key) {
                        if let Some(item) = files_moved(None, &e.value) {
                            moved.push(moved_item(&e.author, &e.key, item));
                        }
                    } else {
                        moved.push(json!({"task": e.author, "key": e.key, "old": null, "new": e.value, "unit": e.unit}));
                    }
                }
            }
        }
        let summ = match home {
            Some(h) => self.store.latest(order_id, h, &format!("{task_id}/summary"))?,
            None => None,
        };
        let arts = match home {
            Some(h) => self.store.latest(order_id, h, &format!("{task_id}/artifacts"))?,
            None => None,
        };
        let mut numbers = vec![];
        let own = format!("{task_id}/");
        for page in &d.writes {
            if page == "journal" {
                continue;
            }
            for e in self.store.entries(order_id, page, Find { author: Some(task_id), ..Default::default() })? {
                let name = e.key.strip_prefix(own.as_str()).unwrap_or("");
                if !name.is_empty() && !RESERVED_NAMES.contains(&name) && !name.contains('/') {
                    numbers.push(json!({"name": name, "value": e.value, "unit": e.unit, "rung": e.rung, "page": page}));
                }
            }
        }
        let files: Vec<Value> = arts.as_ref().map_or_else(Vec::new, |a| {
            files_of(&a.value)
                .iter()
                .map(|f| json!({"name": f.get("name"), "path": f.get("path"), "sha256": f.get("sha256")}))
                .collect()
        });
        let summary = summ.map_or_else(|| json!(""), |s| s.value);
        Ok(Some(json!({
            "moved": moved,
            "reopened": st.reopened,
            "version": st.result_version,
            "previous": {"numbers": numbers, "summary": summary, "artifacts": files},
        })))
    }

    /// The attempt whose folder holds the result of the task's last post (DESIGN 5.5 U).
    pub fn last_post(&self, order_id: &str, task_id: &str) -> Result<Option<Attempt>> {
        let _lock = self.store.lock();
        let attempt_id = self.store.get_state(order_id, task_id)?.post_attempt;
        match attempt_id {
            Some(id) => self.store.get_attempt(id),
            None => Ok(None),
        }
    }

    /// What the task's latest post stood on: its summary's inputs, else those of its newest entry.
    fn own_provenance(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> {
        let graph = self.graph(order_id)?;
        let home = default_page(task_of(&graph, task_id)?);
        let summ = match home {
            Some(h) => self.store.latest(order_id, h, &format!("{task_id}/summary"))?,
            None => None,
        };
        if let Some(summ) = summ {
            return Ok(summ.inputs);
        }
        // the newest entry; on a tie the first one, as Python's max does
        let mut best: Option<Entry> = None;
        for page in PAGES {
            for e in self.store.entries(order_id, page, Find { author: Some(task_id), ..Default::default() })? {
                if e.inputs.is_empty() {
                    continue;
                }
                if best.as_ref().is_none_or(|b| e.created_at > b.created_at) {
                    best = Some(e);
                }
            }
        }
        Ok(best.map_or_else(Vec::new, |e| e.inputs))
    }

    /// How far each rung has been off its estimate, grouped by (from, to) rung (DESIGN 5.5 G).
    pub fn rung_gaps(&self, order_id: &str) -> Result<Vec<Value>> {
        let _lock = self.store.lock();
        // (from, to) -> the "off" values, in the order the groups first appear
        let mut groups: Vec<((Value, Value), Vec<Value>)> = vec![];
        for e in self.store.entries(order_id, "tests", Find { prefix: Some("rung-gap/"), ..Default::default() })? {
            if !e.value.is_object() {
                continue;
            }
            let from = e.value.get("from").cloned().unwrap_or(Value::Null);
            let to = e.value.get("to").cloned().unwrap_or(Value::Null);
            let off = e.value.get("off").cloned().unwrap_or(Value::Null);
            match groups.iter_mut().find(|((f, t), _)| same(f, &from) && same(t, &to)) {
                Some((_, offs)) => offs.push(off),
                None => groups.push(((from, to), vec![off])),
            }
        }
        groups.sort_by_key(|((lo, hi), _)| (rung_rank(lo), rung_rank(hi)));
        Ok(groups
            .into_iter()
            .map(|((lo, hi), offs)| {
                let vals: Vec<&Value> = offs.iter().filter(|o| is_num(o)).collect();
                json!({
                    "from": lo,
                    "to": hi,
                    "count": offs.len(),
                    "median": median(&vals),
                    "worst": worst(&vals),
                })
            })
            .collect())
    }

    /// The hidden items of every sealed file: [{"task","name","items"}]. Only the engine and checkers read them.
    pub fn sealed_items(&self, order_id: &str) -> Result<Vec<Value>> {
        let _lock = self.store.lock();
        let graph = self.graph(order_id)?;
        let mut out = vec![];
        for d in graph.tasks.values() {
            if !d.has_tool("seal-tests") {
                continue;
            }
            let prefix = format!("{}/sealed/", d.id);
            let find = Find { prefix: Some(&prefix), include_hidden: true, ..Default::default() };
            for e in self.store.entries(order_id, "tests", find)? {
                let name = e.key.strip_prefix(prefix.as_str()).unwrap_or("");
                out.push(json!({"task": d.id, "name": name, "items": e.value["items"]}));
            }
        }
        Ok(out)
    }
}

/// Keys that are stored but never count as a move (DESIGN 5.5 C, D and G).
pub(crate) fn never_moves(key: &str) -> bool {
    let mut parts = key.split('/');
    let first = parts.next();
    let second = parts.next();
    matches!(first, Some("rung-gap" | "machine" | "stage-cap")) || second.is_some_and(|p| NEVER_MOVES.contains(&p))
}

/// The state of a task that the order has (NotFound when it has none).
pub(crate) fn state_of<'s>(states: &'s IndexMap<String, TaskState>, task_id: &str) -> Result<&'s TaskState> {
    states.get(task_id).ok_or_else(|| Error::not_found(task_id))
}

/// The pages a task's dependencies are read from: every page, the journal only when the task reads it.
fn read_pages(d: &TaskDef) -> Vec<&'static str> {
    PAGES.iter().copied().filter(|p| *p != "journal" || d.reads_from("journal")).collect()
}

/// Entries already added, by (page, key, version): the same entry is listed once.
#[derive(Default)]
struct Found {
    seen: HashSet<(String, String, i64)>,
    entries: Vec<Entry>,
}

impl Found {
    fn add(&mut self, items: Vec<Entry>) {
        for e in items {
            if self.seen.insert((e.page.clone(), e.key.clone(), e.version)) {
                self.entries.push(e);
            }
        }
    }
}

/// The page, key and version of one provenance item ({"page","key","version"}).
fn input_parts(p: &Value) -> (String, String, Option<i64>) {
    let text = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    (text("page"), text("key"), p.get("version").and_then(Value::as_i64))
}

/// A key ends a task's artifacts entry: "<task>/artifacts".
fn is_artifacts_key(key: &str) -> bool {
    key.ends_with("/artifacts") && key.split('/').count() == 2
}

/// The files of an artifacts value. Anything that is not a file object is left out.
fn files_of(value: &Value) -> Vec<&Map<String, Value>> {
    let items = value.get("files").and_then(Value::as_array);
    items.map_or_else(Vec::new, |items| items.iter().filter_map(Value::as_object).collect())
}

/// The files that differ between two artifacts values: (files gone, files added), gone None when empty. None when they
/// hold the same files.
pub(crate) fn files_moved(old: Option<&Value>, new: &Value) -> Option<(Value, Value)> {
    let old_files = old.map_or_else(Vec::new, files_of);
    let new_files = files_of(new);
    let id = |f: &Map<String, Value>| (f.get("name").cloned(), f.get("sha256").cloned());
    let old_ids: Vec<_> = old_files.iter().map(|f| id(f)).collect();
    let new_ids: Vec<_> = new_files.iter().map(|f| id(f)).collect();
    let brief = |f: &Map<String, Value>| json!({"name": f.get("name"), "sha256": f.get("sha256")});
    let gone: Vec<Value> = old_files.iter().zip(&old_ids).filter(|(_, i)| !new_ids.contains(i)).map(|(f, _)| brief(f)).collect();
    let added: Vec<Value> = new_files.iter().zip(&new_ids).filter(|(_, i)| !old_ids.contains(i)).map(|(f, _)| brief(f)).collect();
    if gone.is_empty() && added.is_empty() {
        return None;
    }
    let gone = if gone.is_empty() { Value::Null } else { Value::Array(gone) };
    Some((gone, Value::Array(added)))
}

/// One moved artifacts item: {"task","key","old","new","unit"}.
fn moved_item(author: &str, key: &str, (old, new): (Value, Value)) -> Value {
    json!({"task": author, "key": key, "old": old, "new": new, "unit": null})
}

/// The rung's place in the chain, unknown rungs last (Python's rank).
fn rung_rank(rung: &Value) -> usize {
    rung.as_str().and_then(|r| RUNGS.iter().position(|x| *x == r)).unwrap_or(RUNGS.len())
}

fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

/// statistics.median: the middle value (its own type) for an odd count, else the mean of the two middle ones.
fn median(vals: &[&Value]) -> Value {
    let mut sorted = vals.to_vec();
    sorted.sort_by(|a, b| number(a).total_cmp(&number(b)));
    let n = sorted.len();
    if n == 0 {
        return Value::Null;
    }
    if n % 2 == 1 {
        return sorted.get(n / 2).map_or(Value::Null, |v| (*v).clone());
    }
    match (sorted.get(n / 2 - 1), sorted.get(n / 2)) {
        (Some(a), Some(b)) => json!((number(a) + number(b)) / 2.0),
        _ => Value::Null,
    }
}

/// max(): the first of the largest values.
fn worst(vals: &[&Value]) -> Value {
    let mut best: Option<&Value> = None;
    for v in vals {
        if best.is_none_or(|b| number(v) > number(b)) {
            best = Some(v);
        }
    }
    best.map_or(Value::Null, |v| (*v).clone())
}
