//! Loads the blueprint (parallel/src/data.json) and computes its work graph exactly as parallel/src/graph.js does.

use crate::Error;
use crate::Result;
use crate::contracts::TaskDef;
use crate::py::repr_str;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

/// The blueprint as data: tasks, stages, pages, tools and simulation settings.
#[derive(Debug, Clone)]
pub struct Blueprint {
    pub raw: Value,
    /// tasks by id, in file order
    pub tasks: IndexMap<String, TaskDef>,
    pub stage_order: Vec<String>,
    pub stages: IndexMap<String, Value>,
    pub maker_tools: IndexSet<String>,
}

impl Blueprint {
    pub fn new(raw: Value) -> Result<Blueprint> {
        for key in ["meta", "sim", "pool"] {
            part(&raw, key)?;
        }
        part(part(&raw, "pool")?, "loops")?;

        let mut tasks = IndexMap::new();
        for item in array(&raw, "tasks")? {
            let task = TaskDef::from_value(item)?;
            tasks.insert(task.id.clone(), task);
        }

        let mut stage_order = Vec::new();
        let mut stages = IndexMap::new();
        for stage in array(&raw, "stages")? {
            let id = text_of(stage, "id")?;
            stage_order.push(id.clone());
            stages.insert(id, stage.clone());
        }

        let mut maker_tools = IndexSet::new();
        for tool in array(&raw, "makerTools")? {
            maker_tools.insert(text(tool, "makerTools")?);
        }
        Ok(Blueprint { raw, tasks, stage_order, stages, maker_tools })
    }

    /// Reads the blueprint JSON (default: util::blueprint_json()).
    pub fn load(path: Option<&Path>) -> Result<Blueprint> {
        let path = path.map(Path::to_path_buf).unwrap_or_else(crate::util::blueprint_json);
        let text = std::fs::read_to_string(&path)?;
        Blueprint::new(serde_json::from_str(&text)?)
    }

    /// raw["sim"]
    pub fn sim(&self) -> &Value {
        &self.raw["sim"]
    }

    /// Copies of the raw task JSON, in file order.
    pub fn task_dicts(&self) -> Vec<Value> {
        self.raw["tasks"].as_array().cloned().unwrap_or_default()
    }

    /// Every tool any task lists, sorted.
    pub fn tool_names(&self) -> Vec<String> {
        let names: BTreeSet<&str> = self.tasks.values().flat_map(|t| t.tools.iter().map(String::as_str)).collect();
        names.into_iter().map(str::to_owned).collect()
    }

    /// A ruler is a tool of the blueprint that the maker may never change (checksum-locked).
    pub fn is_ruler(&self, name: &str) -> bool {
        self.tasks.values().any(|t| t.has_tool(name)) && !self.maker_tools.contains(name)
    }

    /// Tasks that may build the tool, as exported in the blueprint's toolBuilders (empty if none).
    pub fn tool_builders(&self, name: &str) -> Vec<String> {
        let builders = self.raw.get("toolBuilders").and_then(|all| all.get(name)).and_then(Value::as_array);
        builders.into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect()
    }

    /// Every requirement id any task cites, sorted.
    pub fn req_ids(&self) -> Vec<String> {
        let ids: BTreeSet<&str> = self.tasks.values().flat_map(|t| t.req.iter().map(String::as_str)).collect();
        ids.into_iter().map(str::to_owned).collect()
    }

    /// A list of plain error lines; empty when the blueprint is consistent.
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let pages: HashSet<&str> =
            self.raw.get("pages").and_then(Value::as_array).into_iter().flatten().filter_map(|p| p["id"].as_str()).collect();
        for t in self.tasks.values() {
            for dep in &t.needs {
                if !self.tasks.contains_key(dep) {
                    errors.push(format!("{}: unknown need {}", t.id, repr_str(dep)));
                }
            }
            for dep in &t.uses {
                if !self.tasks.contains_key(dep) {
                    errors.push(format!("{}: unknown use {}", t.id, repr_str(dep)));
                }
            }
            let needs: BTreeSet<&str> = t.needs.iter().map(String::as_str).collect();
            for both in t.uses.iter().map(String::as_str).filter(|u| needs.contains(u)).collect::<BTreeSet<_>>() {
                errors.push(format!("{}: {} is both a need and a use", t.id, repr_str(both)));
            }
            for page in t.reads.iter().chain(&t.writes) {
                if !pages.contains(page.as_str()) {
                    errors.push(format!("{}: unknown page {}", t.id, repr_str(page)));
                }
            }
            match self.stages.get(&t.stage) {
                None => errors.push(format!("{}: unknown stage {}", t.id, repr_str(&t.stage))),
                Some(stage) => {
                    let lanes: Vec<&str> = stage
                        .get("lanes")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|l| l["id"].as_str())
                        .collect();
                    if !lanes.contains(&t.lane.as_str()) {
                        errors.push(format!(
                            "{}: unknown lane {} in stage {}",
                            t.id,
                            repr_str(&t.lane),
                            repr_str(&t.stage)
                        ));
                    }
                }
            }
        }
        let all: Vec<&TaskDef> = self.tasks.values().collect();
        let (_, stuck) = topo_order(&all);
        if !stuck.is_empty() {
            errors.push(format!("cycle in needs among: {}", stuck.join(", ")));
        }
        errors
    }
}

/// A required part of the blueprint JSON. Python raised KeyError here; the text names the part.
fn part<'a>(raw: &'a Value, key: &str) -> Result<&'a Value> {
    raw.get(key).ok_or_else(|| Error::invalid(format!("the blueprint has no {key}")))
}

fn array<'a>(raw: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    part(raw, key)?.as_array().ok_or_else(|| Error::invalid(format!("the blueprint's {key} is not a list")))
}

fn text(value: &Value, what: &str) -> Result<String> {
    value.as_str().map(str::to_owned).ok_or_else(|| Error::invalid(format!("an entry of {what} is not text")))
}

fn text_of(value: &Value, key: &str) -> Result<String> {
    text(part(value, key)?, key)
}

/// Task ids with every need before its feed, plus the ids stuck in (or behind) a cycle. Needs that are not tasks are
/// ignored here: the caller reports them.
fn topo_order(tasks: &[&TaskDef]) -> (Vec<String>, Vec<String>) {
    let ids: HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    let mut need_sets: IndexMap<&str, IndexSet<&str>> = IndexMap::new();
    for t in tasks {
        let needs = t.needs.iter().map(String::as_str).filter(|n| ids.contains(n)).collect();
        need_sets.insert(t.id.as_str(), needs);
    }
    let mut feeds: IndexMap<&str, Vec<&str>> = ids.iter().map(|i| (*i, Vec::new())).collect();
    for (tid, needs) in &need_sets {
        for &n in needs {
            feeds.entry(n).or_default().push(*tid);
        }
    }
    let mut left: IndexMap<&str, usize> = need_sets.iter().map(|(tid, needs)| (*tid, needs.len())).collect();
    let mut queue: VecDeque<&str> = left.iter().filter(|(_, k)| **k == 0).map(|(tid, _)| *tid).collect();
    let mut order = Vec::new();
    while let Some(cur) = queue.pop_front() {
        order.push(cur.to_string());
        for &f in feeds.get(cur).map_or(&[][..], Vec::as_slice) {
            if let Some(k) = left.get_mut(f) {
                *k -= 1;
                if *k == 0 {
                    queue.push_back(f);
                }
            }
        }
    }
    let mut stuck: Vec<String> = left.iter().filter(|(_, k)| **k > 0).map(|(tid, _)| tid.to_string()).collect();
    stuck.sort();
    (order, stuck)
}

/// The static work graph: who feeds whom, how many steps deep, and the ready-list rank (DESIGN.md 4.2).
#[derive(Debug)]
pub struct Graph {
    pub tasks: IndexMap<String, TaskDef>,
    pub feeds: IndexMap<String, Vec<String>>,
    pub used_by: IndexMap<String, Vec<String>>,
    uses: IndexMap<String, Vec<String>>,
    pub step: IndexMap<String, i64>,
    pub remaining: IndexMap<String, i64>,
    pub max_step: i64,
    pub rank: Vec<String>,
    pub critical: HashSet<String>,
    before: Mutex<IndexMap<String, Arc<Vec<String>>>>,
}

impl Graph {
    pub fn new(tasks: &[TaskDef], stage_order: &[String], extra_uses: &IndexMap<String, Vec<String>>) -> Result<Graph> {
        let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let tasks: IndexMap<String, TaskDef> = tasks.iter().map(|t| (t.id.clone(), t.clone())).collect();
        let stage_index: HashMap<&str, usize> = stage_order.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
        let mut feeds: IndexMap<String, Vec<String>> = ids.iter().map(|i| (i.clone(), Vec::new())).collect();
        let mut used_by: IndexMap<String, Vec<String>> = feeds.clone();
        let mut uses: IndexMap<String, Vec<String>> = IndexMap::new();
        for t in tasks.values() {
            if !stage_index.contains_key(t.stage.as_str()) {
                return Err(Error::invalid(format!("{}: unknown stage {}", t.id, repr_str(&t.stage))));
            }
            for n in &t.needs {
                if !tasks.contains_key(n) {
                    return Err(Error::invalid(format!("{}: unknown need {}", t.id, repr_str(n))));
                }
                feeds.entry(n.clone()).or_default().push(t.id.clone());
            }
            for u in &t.uses {
                if !tasks.contains_key(u) {
                    return Err(Error::invalid(format!("{}: unknown use {}", t.id, repr_str(u))));
                }
                used_by.entry(u.clone()).or_default().push(t.id.clone());
            }
            uses.insert(t.id.clone(), t.uses.clone());
        }
        for (user, targets) in extra_uses {
            if !tasks.contains_key(user) {
                return Err(Error::invalid(format!("extra_uses: unknown task {}", repr_str(user))));
            }
            for target in targets {
                if !tasks.contains_key(target) {
                    return Err(Error::invalid(format!("extra_uses: unknown task {}", repr_str(target))));
                }
                let users = used_by.entry(target.clone()).or_default();
                if !users.contains(user) {
                    users.push(user.clone());
                }
                let targets_of = uses.entry(user.clone()).or_default();
                if !targets_of.contains(target) {
                    targets_of.push(target.clone());
                }
            }
        }

        let all: Vec<&TaskDef> = tasks.values().collect();
        let (order, stuck) = topo_order(&all);
        if !stuck.is_empty() {
            return Err(Error::invalid(format!("cycle in needs among: {}", stuck.join(", "))));
        }
        let mut step: IndexMap<String, i64> = IndexMap::new();
        for tid in &order {
            let Some(task) = tasks.get(tid) else { continue };
            let deepest = task.needs.iter().filter_map(|n| step.get(n)).max().copied().unwrap_or(0);
            step.insert(tid.clone(), 1 + deepest);
        }
        let mut remaining: IndexMap<String, i64> = IndexMap::new();
        for tid in order.iter().rev() {
            let longest = feeds.get(tid).into_iter().flatten().filter_map(|f| remaining.get(f)).map(|r| 1 + r).max();
            remaining.insert(tid.clone(), longest.unwrap_or(0));
        }
        let max_step = step.values().max().copied().unwrap_or(0);
        let stage_of = |id: &str| tasks.get(id).and_then(|t| stage_index.get(t.stage.as_str())).copied().unwrap_or(0);
        let key = |id: &String| {
            let left = remaining.get(id).copied().unwrap_or(0);
            let here = step.get(id).copied().unwrap_or(0);
            (-left, stage_of(id), here)
        };
        let mut rank = ids.clone();
        rank.sort_by(|a, b| key(a).cmp(&key(b)).then_with(|| a.cmp(b)));
        let critical = ids
            .iter()
            .filter(|i| step.get(*i).copied().unwrap_or(0) + remaining.get(*i).copied().unwrap_or(0) == max_step)
            .cloned()
            .collect();
        Ok(Graph { tasks, feeds, used_by, uses, step, remaining, max_step, rank, critical, before: Mutex::new(IndexMap::new()) })
    }

    /// Static uses plus any extra uses for this task.
    pub fn uses_of(&self, task_id: &str) -> &[String] {
        self.uses.get(task_id).map_or(&[], Vec::as_slice)
    }

    /// Everything upstream of a task, through needs and uses, in rank order (computed once per task, then kept).
    pub fn before(&self, task_id: &str) -> Arc<Vec<String>> {
        if let Some(found) = self.before.lock().get(task_id) {
            return found.clone();
        }
        let after = reach(task_id, |t| self.feeds.get(t).cloned().unwrap_or_default(), None);
        let found = reach(
            task_id,
            |t| {
                let mut next = self.tasks.get(t).map_or_else(Vec::new, |task| task.needs.clone());
                next.extend(self.uses_of(t).iter().cloned());
                next
            },
            Some(&after),
        );
        let upstream = Arc::new(self.rank.iter().filter(|t| found.contains(*t)).cloned().collect::<Vec<_>>());
        self.before.lock().insert(task_id.to_string(), upstream.clone());
        upstream
    }

    /// Tasks that feed this one or use it, no duplicates, feeds first.
    pub fn dependents(&self, task_id: &str) -> Vec<String> {
        let feeds = self.feeds.get(task_id).into_iter().flatten();
        let users = self.used_by.get(task_id).into_iter().flatten();
        let seen: IndexSet<String> = feeds.chain(users).cloned().collect();
        seen.into_iter().collect()
    }
}

/// Every task reached from start (not start itself) by repeating step, never through one in skip.
fn reach(start: &str, step: impl Fn(&str) -> Vec<String>, skip: Option<&HashSet<String>>) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut todo = vec![start.to_string()];
    while let Some(cur) = todo.pop() {
        for n in step(&cur) {
            if n != start && !seen.contains(&n) && !skip.is_some_and(|s| s.contains(&n)) {
                seen.insert(n.clone());
                todo.push(n);
            }
        }
    }
    seen
}

#[cfg(test)]
#[path = "blueprint_tests.rs"]
mod tests;
