//! READ: what a try reads, written to its inputs/ and tools/ folders (DESIGN §5.1).

use super::files;
use super::{Flow, Inputs, Job, TaskLoop};
use factory_agents::testrun::Files;
use factory_core::contracts::{Entry, InputsInfo, OrderRow, RUNGS, TaskDef};
use factory_core::py::{self, Style};
use factory_core::store::Find;
use factory_core::util::token_hex;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

/// At most this many lower-rung inputs go to a maker (§5.5 G).
const LOWER_MAX: usize = 5;

/// The task whose files hold the rules that the whole chip keeps: licences and patents.
const RULES_TASK: &str = "clear-rights";

impl TaskLoop {
    /// Writes the try's inputs/ and tools/ folders. The folder name is unique to this claim (§5.4).
    pub(crate) fn read(&self, job: &Job, n: i64, hint: Option<&str>) -> Flow<Inputs> {
        let folder = self.runs_dir.join(job.oid()).join("tasks").join(job.tid()).join(format!("try-{n}-{}", token_hex(3)));
        files::reset(&folder)?;
        let info = self.engine.inputs_for(job.oid(), job.tid())?;
        let deps: Vec<String> = info.versions.keys().cloned().collect();
        let tripwires = if deps.is_empty() { IndexMap::new() } else { self.engine.tripwires(job.oid(), &deps)? };
        let gaps = if job.task.reads.iter().any(|r| r == "tests") { self.engine.rung_gaps(job.oid())? } else { Vec::new() };
        let others = if job.task.reads.iter().any(|r| r == "orders") { Some(self.others(job, &deps)?) } else { None };
        let order_dir = self.runs_dir.join(job.oid());
        write_inputs(&folder.join("inputs"), &job.order, &info, &order_dir, &tripwires, &gaps, others.as_ref())?;
        if let Some(rules) = self.design_rules(job, &order_dir)? {
            files::dump(&folder.join("inputs").join("design_rules.json"), &rules)?;
        }
        let mat = self.tools.materialize(job.oid(), &self.engine.store, &folder.join("tools"), &job.task.tools)?;
        Ok(Inputs {
            n,
            folder,
            tools_index: mat.index,
            expected: mat.expected,
            cases: self.cases(job)?,
            hint: hint.map(str::to_string),
            rerun: self.engine.rerun_context(job.oid(), job.tid())?,
            decisions: self.engine.decisions(job.oid(), job.tid())?,
            sealed: self.sealed(job)?,
            repairs: 0,
            info,
        })
    }

    /// The design rules that clear-rights has posted: the list `design_rules` in one of its JSON files, with its scope. Every
    /// other task gets them, also one that has no link to clear-rights: a chip plan put a table into ROM that the rules forbid,
    /// and only freeze-spec would have seen it (PILOT-LOG.md, F27).
    fn design_rules(&self, job: &Job, order_dir: &Path) -> Flow<Option<Value>> {
        if job.tid() == RULES_TASK {
            return Ok(None);
        }
        let Some(posted) = self.engine.store.latest(job.oid(), "orders", &format!("{RULES_TASK}/artifacts"))? else { return Ok(None) };
        for f in posted.value["files"].as_array().into_iter().flatten() {
            let path = text(&f["path"]);
            if !path.ends_with(".json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(order_dir.join(&path)) else { continue };
            let Ok(doc) = serde_json::from_str::<Value>(&raw) else { continue };
            if doc["design_rules"].as_array().is_some_and(|rules| !rules.is_empty()) {
                return Ok(Some(json!({"from": RULES_TASK, "scope": doc["scope"], "design_rules": doc["design_rules"]})));
            }
        }
        Ok(None)
    }

    /// Every case that broke an earlier try, in try order.
    pub(crate) fn cases(&self, job: &Job) -> Flow<Vec<String>> {
        let prefix = format!("{}/case/", job.tid());
        let mut entries = self.engine.store.entries(job.oid(), "tests", Find { prefix: Some(&prefix), ..Find::default() })?;
        entries.sort_by_key(case_number);
        let cases = entries.iter().filter(|e| e.value.is_object()).map(|e| e.value.get("case").map(py::str_of).unwrap_or_default());
        Ok(cases.collect())
    }

    /// Every other number on the Orders page: not the task's own, not its dependencies' and not a reserved name.
    /// Hidden entries are never here (round 7).
    fn others(&self, job: &Job, deps: &[String]) -> Flow<Map<String, Value>> {
        let mut out = Map::new();
        for e in self.engine.store.entries(job.oid(), "orders", Find::default())? {
            if e.author == job.tid() || deps.contains(&e.author) {
                continue;
            }
            let Some((owner, name)) = e.key.split_once('/') else { continue };
            if files::is_number_name(name) && owner == e.author {
                out.insert(e.key.clone(), json!({"value": e.value, "unit": e.unit, "rung": e.rung}));
            }
        }
        Ok(out)
    }

    /// The hidden items of every sealed prompt, by file name <task>-<name>.json, for a task that reads the tests
    /// page (§5.5 H). Makers never get them.
    pub(crate) fn sealed(&self, job: &Job) -> Flow<Files> {
        let mut out = Files::new();
        if !job.task.reads.iter().any(|r| r == "tests") {
            return Ok(out);
        }
        for item in self.engine.sealed_items(job.oid())? {
            let name = format!("{}-{}.json", py::str_of(&item["task"]), py::str_of(&item["name"]));
            out.insert(name, py::dumps_with(&item["items"], Style { sort_keys: false, ascii: false, indent: Some(1) }));
        }
        Ok(out)
    }
}

/// The number at the end of a case's key (0 when there is none).
fn case_number(e: &Entry) -> i64 {
    let tail = e.key.rsplit('/').next().unwrap_or_default();
    let digits = !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit());
    if digits { tail.parse().unwrap_or(0) } else { 0 }
}

/// A value as Python's `str(value or "")`: "" when it is falsy.
pub(crate) fn text(value: &Value) -> String {
    if py::truthy(value) { py::str_of(value) } else { String::new() }
}

fn rung_index(rung: &str) -> Option<usize> {
    RUNGS.iter().position(|r| *r == rung)
}

/// Numeric inputs at a lower rung than this task's, at most LOWER_MAX (§5.5 G).
pub(crate) fn lower_entries(task: &TaskDef, info: &InputsInfo) -> Vec<Value> {
    let Some(mine) = task.rung.as_deref().and_then(rung_index) else { return Vec::new() };
    let mut out = Vec::new();
    for e in &info.entries {
        let Some(rank) = e.rung.as_deref().and_then(rung_index) else { continue };
        if rank >= mine || !e.value.is_number() {
            continue;
        }
        out.push(json!({"key": e.key, "value": e.value, "rung": e.rung}));
        if out.len() == LOWER_MAX {
            break;
        }
    }
    out
}

/// The stored test is used as it is only if it was written for the same versions, cases, decisions and reasons to
/// reopen. Otherwise the checker brings it up to date.
pub(crate) fn reusable(open: &Entry, inp: &Inputs) -> bool {
    let versions: Map<String, Value> = inp.info.versions.iter().map(|(dep, v)| (dep.clone(), json!(v))).collect();
    let stored = &open.value;
    stored["versions"] == Value::Object(versions)
        && stored["cases_covered"] == json!(inp.cases.len())
        && stored["decisions_covered"] == json!(inp.decisions.len())
        && !inp.rerun.as_ref().is_some_and(|r| py::truthy(&r["reopened"]))
}

/// order.json, one <dep>.json per input, library.json, requests.json, journal.json, and rung_gaps.json when there
/// are any (DESIGN §5.1, §5.5 G and N).
pub(crate) fn write_inputs(inputs: &Path, order: &OrderRow, info: &InputsInfo, order_dir: &Path, tripwires: &IndexMap<String, Vec<String>>,
                gaps: &[Value], others: Option<&Map<String, Value>>) -> io::Result<()> {
    fs::create_dir_all(inputs)?;
    let form = if py::truthy(&order.form) { order.form.clone() } else { json!({}) };
    files::dump(&inputs.join("order.json"), &form)?;
    for (dep, version) in &info.versions {
        let trips = tripwires.get(dep).map(Vec::as_slice).unwrap_or_default();
        let doc = dep_doc(dep, *version, &info.entries, inputs, order_dir, trips)?;
        files::dump(&inputs.join(format!("{dep}.json")), &doc)?;
    }
    files::dump(&inputs.join("library.json"), &Value::Object(library_doc(&info.entries, inputs, order_dir)?))?;
    let requests: Map<String, Value> = info.entries.iter().filter(|e| e.page == "requests").map(|e| (e.key.clone(), e.value.clone())).collect();
    files::dump(&inputs.join("requests.json"), &Value::Object(requests))?;
    let journal: Map<String, Value> = info.entries.iter().filter(|e| e.page == "journal").map(|e| (e.key.clone(), e.value.clone())).collect();
    files::dump(&inputs.join("journal.json"), &Value::Object(journal))?;
    if !gaps.is_empty() {
        files::dump(&inputs.join("rung_gaps.json"), &json!(gaps))?;
    }
    if let Some(others) = others.filter(|m| !m.is_empty()) {
        files::dump(&inputs.join("all_numbers.json"), &Value::Object(others.clone()))?;
    }
    Ok(())
}

/// The library page, with each block's files copied to inputs/library/<block>/ (§5.5 X).
fn library_doc(entries: &[Entry], inputs: &Path, order_dir: &Path) -> io::Result<Map<String, Value>> {
    let mut doc = Map::new();
    for e in entries {
        if e.page != "library" || e.key.ends_with("/artifacts") {      // a task's own files go to its dependents
            continue;
        }
        let value = match &e.value {
            Value::Object(map) if !e.key.contains('/') => {
                let files = copy_artifacts(&e.value, &format!("library/{}", e.key), inputs, order_dir)?;
                let mut with_files = map.clone();
                with_files.insert("files".into(), json!(files));
                Value::Object(with_files)
            }
            other => other.clone(),
        };
        doc.insert(e.key.clone(), value);
    }
    Ok(doc)
}

/// What a task posted, as its dependents read it: its numbers with their notes and bands, its summary, its files and
/// its tripwires.
pub(crate) fn dep_doc(dep: &str, version: i64, entries: &[Entry], inputs: &Path, order_dir: &Path, tripwires: &[String]) -> io::Result<Value> {
    let mut notes: HashMap<String, String> = HashMap::new();
    let mut bands = Map::new();
    for e in entries.iter().filter(|e| e.author == dep) {
        match (e.key == format!("{dep}/notes"), e.key == format!("{dep}/bands"), &e.value) {
            (true, _, Value::Object(map)) => notes = map.iter().map(|(k, v)| (k.clone(), py::str_of(v))).collect(),
            (_, true, Value::Object(map)) => bands = map.clone(),
            _ => {}
        }
    }
    let prefix = format!("{dep}/");
    let mut summary = String::new();
    let mut artifacts: Vec<String> = Vec::new();
    let mut numbers = Map::new();
    for e in entries.iter().filter(|e| e.author == dep) {
        let Some(name) = e.key.strip_prefix(&prefix) else { continue };
        if name == "summary" {            // reserved names: only the engine writes them, on the task's home page
            summary = text(&e.value);
        } else if name == "artifacts" {
            artifacts.extend(copy_artifacts(&e.value, dep, inputs, order_dir)?);
        } else if files::is_number_name(name) {
            let mut number = json!({"value": e.value, "unit": e.unit, "rung": e.rung, "page": e.page,
                                    "note": notes.get(name).cloned().unwrap_or_default()});
            if let Some(band) = bands.get(name) {          // a band the estimate was given: the later measurement must fall inside (round 7)
                number["band"] = band.clone();
            }
            numbers.insert(name.to_string(), number);
        }
    }
    Ok(json!({"task": dep, "result_version": version, "numbers": numbers, "summary": summary, "artifacts": artifacts,
              "tripwires": tripwires}))
}

/// Copies the files of an entry read-only into inputs/<dep>/, each under its listed path (§5.5 M). Returns their
/// paths, which start with inputs/.
pub(crate) fn copy_artifacts(value: &Value, dep: &str, inputs: &Path, order_dir: &Path) -> io::Result<Vec<String>> {
    let Some(listed) = value["files"].as_array() else { return Ok(Vec::new()) };
    let dest_dir = inputs.join(dep);
    let mut made = Vec::new();
    for f in listed.iter().filter(|f| f.is_object()) {
        let src = order_dir.join(text(&f["path"]));
        if !src.is_file() {
            continue;
        }
        let listed_name = text(&f["name"]);
        let name = if listed_name.is_empty() {
            src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            listed_name
        };
        let Some(rel) = files::rel_name(&name) else { continue };
        files::copy_read_only(&src, &dest_dir.join(&rel))?;
        made.push(format!("inputs/{dep}/{rel}"));
    }
    Ok(made)
}
