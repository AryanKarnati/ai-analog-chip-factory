//! Posting: a maker's answer goes to the pages, and everything that stands on it moves (DESIGN §4.5, §4.6).

use crate::Engine;
use crate::core::{BAND_CHECK_LIMIT, RUNG_CHAIN, default_page, is_done, is_num, name_error, task_of};
use crate::requests::Journal;
use crate::stash::{Copied, FOLDER_MAX, Stash, with_open_folders};
use factory_core::contracts::{Entry, PAGES, RUNGS, Status, Step, TaskDef};
use factory_core::py;
use factory_core::store::{Find, Put};
use factory_core::{Error, Result};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The end of a post, a signature or the foundry's acceptance.
pub(crate) struct Landing<'a> {
    pub used: &'a IndexMap<String, i64>,
    pub changed: bool,
    /// the kind and the text of the log line
    pub kind: &'a str,
    pub message: &'a str,
    pub loop_id: Option<&'a str>,
    pub data: Value,
    pub attempt_id: Option<i64>,
}

/// What one post writes, gathered once.
struct Posting<'a> {
    order_id: &'a str,
    d: &'a TaskDef,
    answer: &'a Value,
    attempt_id: Option<i64>,
    prov: &'a [Value],
    stash: &'a Stash,
    /// the files the answer hands over as sealed test items
    sealed: HashSet<PathBuf>,
}

impl<'a> Posting<'a> {
    /// The put of an entry this post writes for `author`: the attempt and the inputs of the post.
    fn put_as<'s>(&'s self, author: &'s str) -> Put<'s> {
        Put { attempt_id: self.attempt_id, inputs: self.prov, ..Put::by(author) }
    }
}

/// The numbers' notes and bands for the summary page, and the names whose claimed rung was refused.
#[derive(Default)]
struct NumberNotes {
    notes: Map<String, Value>,
    bands: Map<String, Value>,
    refused: Vec<String>,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub fn post(&self, order_id: &str, task_id: &str, loop_id: &str, attempt_id: Option<i64>, answer: &Value,
                used_versions: &IndexMap<String, i64>, approach_dir: Option<&Path>, held: bool) -> Result<()> {
        let d = self.task_def(order_id, task_id)?;
        let answer = &with_open_folders(answer, approach_dir);
        let stash = self.stash_answer(order_id, &d, answer, approach_dir)?;
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        self.require_lease(order_id, task_id, loop_id)?;
        self.change(order_id, || {
            let prov = self.provenance(order_id, task_id)?;
            let mut changed = self.write_answer(order_id, &d, answer, attempt_id, &prov, &stash)?;
            if self.store.get_state(order_id, task_id)?.result_version == 0 {
                changed = true;
                if d.kind == "lab" {
                    self.finish_requests(order_id, &d)?;
                }
            }
            let graph = self.graph(order_id)?;
            let message = if held {
                format!("{task_id} still holds: its earlier result passed its test on the numbers as they are now.")
            } else {
                let oracles = if d.oracle.is_empty() { "no oracle".to_string() } else { d.oracle.join(", ") };
                format!("{task_id} passed its test ({oracles}).")
            };
            let landing = Landing {
                used: used_versions,
                changed,
                kind: "pass",
                message: &message,
                loop_id: Some(loop_id),
                data: json!({"to": graph.dependents(task_id)}),
                attempt_id,
            };
            self.land(order_id, task_id, landing)
        })
    }

    /// Shared bookkeeping for post, sign and foundry accept: version, inputs, DONE, propagate, refresh.
    pub(crate) fn land(&self, order_id: &str, task_id: &str, landing: Landing) -> Result<()> {
        let mut st = self.store.get_state(order_id, task_id)?;
        if landing.changed {
            st.result_version += 1;
        }
        st.lease = None;
        st.lease_expires = None;
        st.progress = None;
        st.status = Status::Ready; // placeholder: refresh derives DONE (or READY/PERSON if stale)
        st.step = Step::Ready;
        st.run_open = false;
        st.last_outcome = Some("pass".into());
        let late = std::mem::take(&mut st.restart); // the order, a tool or an input changed after the run's last look
        st.approach_hint = None; // the council's hint was for the try that is now posted
        st.errors = 0;
        st.inputs = landing.used.clone();
        // a reason to reopen that came after the run read its inputs is still open. A person reads them all at once.
        st.reopened = if landing.kind == "sign" {
            Vec::new()
        } else {
            st.reopened.get(st.reopened_read..).map(<[Value]>::to_vec).unwrap_or_default()
        };
        st.reopened_read = 0;
        if let Some(attempt) = landing.attempt_id {
            st.post_attempt = Some(attempt);
        }
        if let Some(hold) = self.kept.lock().holds.get_mut(order_id) {
            hold.step = None; // a successful post clears the doubling of holds
        }
        let current = self.current_versions(order_id, task_id)?;
        let moved = current.iter().any(|(dep, v)| st.inputs.get(dep).copied().unwrap_or(0) != *v);
        st.stale = late || !st.reopened.is_empty() || moved;
        self.store.save_state(&st)?;
        self.finish_planned(order_id)?;
        self.mark(order_id);
        let data = match landing.data {
            Value::Null => json!({}),
            data => data,
        };
        self.note_with(order_id, landing.kind, landing.message, Some(task_id), landing.loop_id, data)?;
        if landing.changed {
            self.propagate(order_id, task_id)?;
        }
        self.refresh(order_id)
    }

    /// A number moved: running dependents restart, posted dependents go stale (DESIGN §4.6).
    fn propagate(&self, order_id: &str, task_id: &str) -> Result<()> {
        let graph = self.graph(order_id)?;
        let new_v = self.store.get_state(order_id, task_id)?.result_version;
        for dep_id in graph.dependents(task_id) {
            let mut ds = self.store.get_state(order_id, &dep_id)?;
            if ds.status == Status::Active {
                if ds.claim_inputs.get(task_id).copied().unwrap_or(0) < new_v {
                    ds.restart = true;
                    self.store.save_state(&ds)?;
                    let text = format!("{task_id} landed. {dep_id} reruns on the real numbers.");
                    self.note(order_id, "stale", text, Some(&dep_id))?;
                }
            } else if ds.result_version >= 1 && !ds.stale && ds.inputs.get(task_id).copied().unwrap_or(0) < new_v {
                ds.stale = true;
                self.store.save_state(&ds)?;
                let text = if task_of(&graph, &dep_id)?.kind == "person" {
                    format!("{task_id} moved. {dep_id} needs its signature again.")
                } else {
                    format!("{task_id} moved. {dep_id} reruns on the real numbers.")
                };
                self.note(order_id, "stale", text, Some(&dep_id))?;
            }
        }
        Ok(())
    }

    /// Writes numbers, summary, artifacts, library, requests, tools and journal. True if a changing entry moved.
    /// The summary, the notes and the rung gaps are stored but never count as a move (DESIGN 5.5 C and G).
    pub(crate) fn write_answer(&self, order_id: &str, d: &TaskDef, answer: &Value, attempt_id: Option<i64>, prov: &[Value],
                    stash: &Stash) -> Result<bool> {
        let tid = d.id.as_str();
        let p = Posting {
            order_id,
            d,
            answer,
            attempt_id,
            prov,
            stash,
            sealed: list_of(answer, "seal").iter().map(|s| PathBuf::from(field(s, "file"))).collect(),
        };
        let default = default_page(d);
        let mut numbers = list_of(answer, "numbers");
        if !numbers.is_empty() && default.is_none() {
            let text = format!("{tid} has no page it may write to, so its numbers were refused.");
            self.note(order_id, "error", text, Some(tid))?;
            numbers = &[];
        }
        let mut changed = false;
        let mut acc = NumberNotes::default();
        if let Some(page) = default {
            for n in numbers {
                changed |= self.write_number(&p, n, page, &mut acc)?;
            }
        }
        if !acc.refused.is_empty() {
            let rung = d.rung.as_deref().unwrap_or("None");
            let text = format!("{tid} claimed a rung it does not reach for {}. They are kept at {rung}.", acc.refused.join(", "));
            self.note(order_id, "error", text, Some(tid))?;
        }
        if let Some(home) = default {
            self.write_summary(&p, home, &acc)?;
        }
        changed |= self.write_files(&p)?;
        for lib in list_of(answer, "library") {
            changed |= self.write_block(&p, lib)?;
        }
        for r in list_of(answer, "requests") {
            let kind = required(r, "kind")?;
            let title = required(r, "title")?;
            let detail = required(r, "detail")?;
            let made_by = r.get("made_by").filter(|v| !v.is_null()).map(py::str_of);
            self.open_request(order_id, tid, &kind, &title, &detail, made_by.as_deref())?;
        }
        for t in list_of(answer, "tools") {
            self.accept_tool(order_id, d, t, attempt_id, stash)?;
        }
        for j in list_of(answer, "journal") {
            let text = field(j, "finding");
            let rerun = truthy_text(j, "rerun");
            let how = Journal { kind: "finding", rerun: rerun.as_deref(), tripwire: None };
            self.write_journal(order_id, tid, &text, how)?;
        }
        Ok(changed)
    }

    /// One number of the answer: its name, its page, its rung and unit, and the notes and bands it brings.
    fn write_number(&self, p: &Posting, n: &Value, page_default: &str, acc: &mut NumberNotes) -> Result<bool> {
        let tid = p.d.id.as_str();
        let name = name_of(n, "name");
        if let Some(why) = name_error(&name) {
            self.note(p.order_id, "error", format!("{tid} used a number name {why}: {name}."), Some(tid))?;
            return Ok(false);
        }
        let page = match n.get("page").filter(|v| py::truthy(v)) {
            Some(v) => py::str_of(v),
            None => page_default.to_string(),
        };
        if !p.d.writes_to(&page) {
            self.refuse_page(p.order_id, tid, &page)?;
            return Ok(false);
        }
        let key = format!("{tid}/{name}");
        let unit = truthy_text(n, "unit");
        let claimed = truthy_text(n, "rung");
        let rung = rung_for(p.d, claimed.as_deref());
        if claimed.is_some() && rung != claimed {
            acc.refused.push(name.clone());
        }
        let value = n.get("value").cloned().unwrap_or(Value::Null);
        let before = self.store.latest(p.order_id, &page, &key)?;
        let put = Put { rung: rung.as_deref(), unit: unit.as_deref(), ..p.put_as(tid) };
        let (_, wrote) = self.store.put_entry(p.order_id, &page, &key, &value, put)?;
        if let (true, Some(old)) = (wrote, before.as_ref()) {
            // the same key posted again at a higher rung
            self.note_gap(p.order_id, &key, rung.as_deref(), &value, unit.as_deref(), &key, Some(old))?;
        }
        if let Some(est) = n.get("checks").and_then(Value::as_str).filter(|e| !e.is_empty() && *e != key) {
            let estimate = self.find_latest(p.order_id, est)?;
            self.note_gap(p.order_id, &key, rung.as_deref(), &value, unit.as_deref(), est, estimate.as_ref())?;
            if wrote {
                self.band_check(p.order_id, tid, est, &value, unit.as_deref(), rung.as_deref())?;
            }
        }
        if let Some(note) = n.get("note").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            acc.notes.insert(name.clone(), json!(note));
        }
        if let Some((low, high)) = band_of(n.get("band")) {
            acc.bands.insert(name, json!([low, high]));
        }
        Ok(wrote)
    }

    /// The summary, and the notes and bands of the numbers, on the task's home page (DESIGN §5.4).
    fn write_summary(&self, p: &Posting, home: &str, acc: &NumberNotes) -> Result<()> {
        let tid = p.d.id.as_str();
        let summary = p.answer.get("summary").cloned().unwrap_or_else(|| json!(""));
        self.store.put_entry(p.order_id, home, &format!("{tid}/summary"), &summary, p.put_as(tid))?;
        if !acc.notes.is_empty() {
            let notes = Value::Object(acc.notes.clone());
            self.store.put_entry(p.order_id, home, &format!("{tid}/notes"), &notes, p.put_as(tid))?;
        }
        if !acc.bands.is_empty() {
            let bands = Value::Object(acc.bands.clone());
            self.store.put_entry(p.order_id, home, &format!("{tid}/bands"), &bands, p.put_as(tid))?;
        }
        Ok(())
    }

    /// The seal-tests answers, then the files the task keeps on its home page (DESIGN §5.4, §5.5 H).
    fn write_files(&self, p: &Posting) -> Result<bool> {
        let tid = p.d.id.as_str();
        let mut arts: Vec<String> = Vec::new();
        for a in list_of(p.answer, "artifacts") {
            let name = text_of(a);
            if !arts.contains(&name) {
                arts.push(name);
            }
        }
        for seal in list_of(p.answer, "seal") {
            let file = field(seal, "file");
            let Some(info) = p.stash.seals.get(&file) else {
                let text = format!("{tid} could not seal {file}. It lists no seal-tests tool or writes no page. It was skipped.");
                self.note(p.order_id, "error", text, Some(tid))?;
                continue;
            };
            let value = json!({
                "items": info.items,
                "seed": info.seed,
                "hidden_share": info.hidden_share,
                "count": info.count,
            });
            let put = Put { hidden: true, attempt_id: p.attempt_id, ..Put::by("factory") };
            self.store.put_entry(p.order_id, "tests", &format!("{tid}/sealed/{}", info.stem), &value, put)?;
            if !arts.contains(&info.name) {
                arts.push(info.name.clone());
            }
        }
        let Some(home) = default_page(p.d) else {
            if !arts.is_empty() {
                self.note(p.order_id, "error", format!("{tid} writes no page, so its files were not kept."), Some(tid))?;
            }
            return Ok(false);
        };
        if arts.is_empty() {
            return Ok(false);
        }
        let files = self.kept_files(p, &arts)?;
        if files.is_empty() {
            return Ok(false);
        }
        let value = json!({"files": files});
        let (_, wrote) = self.store.put_entry(p.order_id, home, &format!("{tid}/artifacts"), &value, p.put_as(tid))?;
        Ok(wrote)
    }

    /// The copies of these files, as a page value lists them. A file that was not kept is left out and logged.
    fn kept_files(&self, p: &Posting, names: &[String]) -> Result<Vec<Value>> {
        let tid = p.d.id.as_str();
        let mut files = Vec::new();
        for name in names {
            let copied = p.stash.artifacts.get(name);
            if p.sealed.contains(Path::new(name)) || matches!(copied, Some(Copied::Sealed)) {
                let text = format!("{tid} listed {name}, which holds sealed items. It was not kept.");
                self.note(p.order_id, "error", text, Some(tid))?;
            } else if let Some(Copied::File(s)) = copied {
                files.push(json!({"name": name, "path": s.path, "sha256": s.sha, "bytes": s.bytes}));
            } else if matches!(copied, Some(Copied::Crowded)) {
                let text = format!("{tid} listed {name}, a folder of more than {FOLDER_MAX} files. It was not kept.");
                self.note(p.order_id, "error", text, Some(tid))?;
            } else {
                let text = format!("{tid} listed {name}, which is missing or outside its folder. It was skipped.");
                self.note(p.order_id, "error", text, Some(tid))?;
            }
        }
        Ok(files)
    }

    /// A library block: its description and files, kept under the name it is given (DESIGN 5.5 Library).
    fn write_block(&self, p: &Posting, lib: &Value) -> Result<bool> {
        let tid = p.d.id.as_str();
        if !p.d.writes_to("library") {
            self.refuse_page(p.order_id, tid, "library")?;
            return Ok(false);
        }
        let name = required(lib, "name")?; // a name with a slash would be another task's entry
        if let Some(why) = name_error(&name) {
            self.note(p.order_id, "error", format!("{tid} used a block name {why}: {name}."), Some(tid))?;
            return Ok(false);
        }
        let description = lib.get("description").cloned().unwrap_or_else(|| json!(""));
        let names: Vec<String> = list_of(lib, "files").iter().map(text_of).collect();
        let files = self.kept_files(p, &names)?;
        let value = json!({"description": description, "files": files, "task": tid, "rung": p.d.rung});
        let put = Put { rung: p.d.rung.as_deref(), ..p.put_as(tid) };
        let (_, wrote) = self.store.put_entry(p.order_id, "library", &name, &value, put)?;
        Ok(wrote)
    }

    /// A tool a task built or changed: accepted only if the tools rules allow it (DESIGN §7.2).
    fn accept_tool(&self, order_id: &str, d: &TaskDef, t: &Value, attempt_id: Option<i64>, stash: &Stash) -> Result<()> {
        let tid = d.id.as_str();
        let name = name_of(t, "name");
        let new = self.may_add_tool(d, &name);
        let taken = if new { self.store.latest(order_id, "tools", &name)? } else { None };
        if let Some(taken) = taken {
            let text = format!("{tid} may not add {name}: {} made a tool with that name.", taken.author);
            self.note(order_id, "error", text, Some(tid))?;
            return Ok(());
        }
        let allowed = new || (d.has_tool(&name) && d.writes_to("tools") && self.tools.may_change(d, &name));
        if !allowed {
            let text = if self.blueprint.is_ruler(&name) {
                format!("{tid} tried to change the ruler {name}. Rulers change only by council vote.")
            } else {
                format!("{tid} may not change {name}.")
            };
            self.note(order_id, "error", text, Some(tid))?;
            return Ok(());
        }
        let stored = match stash.tools.get(&name) {
            Some(Copied::File(s)) => s,
            _ => {
                let file = field(t, "file");
                let text = format!("{tid} listed {file} for {name}, which is missing or outside its folder. It was skipped.");
                self.note(order_id, "error", text, Some(tid))?;
                return Ok(());
            }
        };
        let prev = self.store.latest(order_id, "tools", &name)?;
        let ruler = match prev.as_ref().and_then(|p| p.value.get("ruler")) {
            Some(kept) => kept.clone(),
            None => json!(self.blueprint.is_ruler(&name)),
        };
        let builders = if d.dynamic { vec![d.id.clone()] } else { self.blueprint.tool_builders(&name) };
        let value = json!({
            "name": &name,
            "description": t.get("description").cloned().unwrap_or_else(|| json!("")),
            "ruler": ruler,
            "builders": builders,
            "status": "ready",
            "path": &stored.path,
            "sha256": &stored.sha,
        });
        let put = Put { attempt_id, ..Put::by(&d.id) };
        let (_, wrote) = self.store.put_entry(order_id, "tools", &name, &value, put)?;
        if wrote {
            self.stale_on_tool_change(order_id, Some(std::slice::from_ref(&name)), Some(&d.id))?;
        }
        if new {
            self.hand_out_tool(order_id, d, &name)?;
        }
        Ok(())
    }

    /// A lab task that was asked for a tool may add one the factory does not have (DESIGN §7.2).
    pub(crate) fn may_add_tool(&self, d: &TaskDef, name: &str) -> bool {
        d.dynamic
            && d.kind == "lab"
            && d.writes_to("tools")
            && !d.has_tool(name)
            && !self.blueprint.tool_names().iter().any(|t| t == name)
            && name_error(name).is_none()
    }

    /// The new tool joins the tools of the lab task, which may change it later, and of the task that asked for it.
    fn hand_out_tool(&self, order_id: &str, lab: &TaskDef, name: &str) -> Result<()> {
        let mut holders = vec![lab.id.clone()];
        for key in &lab.req {
            if let Some(e) = self.store.latest(order_id, "requests", key)? {
                if let Some(from) = e.value.get("from_task").and_then(Value::as_str) {
                    holders.push(from.to_string());
                }
            }
        }
        let graph = self.graph(order_id)?;
        for tid in holders {
            let Some(task) = graph.tasks.get(&tid) else { continue };
            if !task.has_tool(name) {
                let mut changed = task.clone();
                changed.tools.push(name.to_string());
                self.store.update_order_task(order_id, &changed)?;
            }
        }
        self.forget_graph(order_id);
        Ok(())
    }

    /// A number that measures an estimate again, outside the band its task assumed, reopens that task. At most
    /// BAND_CHECK_LIMIT times per estimate and order; after that only a finding goes to the journal (DESIGN 5.5 band).
    /// A number on the estimate's own rung or a lower one is no better founded: it is only a finding too.
    pub(crate) fn band_check(&self, order_id: &str, tid: &str, est: &str, value: &Value, unit: Option<&str>,
                             rung: Option<&str>) -> Result<()> {
        let Some((est_task, est_name)) = est.split_once('/') else { return Ok(()) };
        if est_task == tid || est_name.is_empty() || !is_num(value) || !self.graph(order_id)?.tasks.contains_key(est_task) {
            return Ok(());
        }
        let Some(bands) = self.find_latest(order_id, &format!("{est_task}/bands"))? else { return Ok(()) };
        let Some(band) = bands.value.get(est_name).and_then(Value::as_array) else { return Ok(()) };
        let (Some(low), Some(high)) = (band.first().and_then(Value::as_f64), band.get(1).and_then(Value::as_f64)) else {
            return Ok(());
        };
        let estimate = self.find_latest(order_id, est)?;
        let est_unit = estimate.as_ref().and_then(|e| e.unit.as_deref()).unwrap_or("").trim();
        let measured_unit = unit.unwrap_or("").trim();
        if !est_unit.is_empty() && !measured_unit.is_empty() && est_unit != measured_unit {
            // a value in nJ is never checked against pJ
            let text = format!("{tid} measured {est} in {measured_unit}, but its band is in {est_unit}, so they were not compared.");
            self.journal_finding(order_id, tid, &text)?;
            return Ok(());
        }
        let Some(x) = value.as_f64() else { return Ok(()) };
        if low <= x && x <= high {
            return Ok(());
        }
        let measured = match unit {
            Some(u) => format!("{} {u}", py::str_of(value)),
            None => py::str_of(value),
        };
        let (low_text, high_text) = (py::float_repr(low), py::float_repr(high));
        let est_rung = estimate.as_ref().and_then(|e| e.rung.as_deref());
        if let (Some(rung), Some(est_rung)) = (rung, est_rung) {
            if rung != "ref" && rung_index(rung) <= rung_index(est_rung) {
                let text = format!("{tid} gives {est} as {measured}, outside the band {low_text} to {high_text} that {est_task} assumed. \
                                    A {rung} does not correct a {est_rung}, so {est_task} does not run again.");
                self.journal_finding(order_id, tid, &text)?;
                return Ok(());
            }
        }
        let stale_count = self.store.events(order_id, 0, i64::MAX, false)?
            .iter()
            .filter(|ev| ev.kind == "stale" && ev.data == json!({"band": est}))
            .count();
        if stale_count as i64 >= BAND_CHECK_LIMIT {
            let text = format!("{tid} measured {est} outside its band again. It was reopened {BAND_CHECK_LIMIT} times for this already.");
            self.journal_finding(order_id, tid, &text)?;
            return Ok(());
        }
        let why = json!({
            "by": tid,
            "question": format!("{tid} measured {est} as {measured}, outside the band {low_text} to {high_text} that {est_task} assumed."),
            "choice": "",
            "argument": "",
            "ruler": null,
        });
        let mut st = self.store.get_state(order_id, est_task)?;
        if self.reopen_one(order_id, &mut st, &why)? {
            let text = format!("{tid} measured {est} outside its band. {est_task} runs again.");
            self.note_with(order_id, "stale", text, Some(est_task), None, json!({"band": est}))?;
        }
        Ok(())
    }

    fn journal_finding(&self, order_id: &str, tid: &str, text: &str) -> Result<()> {
        let how = Journal { kind: "finding", rerun: None, tripwire: None };
        self.write_journal(order_id, tid, text, how)?;
        Ok(())
    }

    /// Writes rung-gap/<task>.<name> when an earlier estimate sat on a lower rung (DESIGN 5.5 G). Never a move.
    #[allow(clippy::too_many_arguments)]
    fn note_gap(&self, order_id: &str, measured_key: &str, rung: Option<&str>, value: &Value, unit: Option<&str>,
                est_key: &str, estimate: Option<&Entry>) -> Result<()> {
        let (Some(estimate), Some(rung)) = (estimate, rung) else { return Ok(()) };
        let Some(est_rung) = estimate.rung.as_deref() else { return Ok(()) };
        let (Some(from), Some(to)) = (rung_index(est_rung), rung_index(rung)) else { return Ok(()) };
        if est_rung == "ref" || from >= to || !(is_num(&estimate.value) && is_num(value)) {
            return Ok(());
        }
        let (Some(measured), Some(est)) = (value.as_f64(), estimate.value.as_f64()) else { return Ok(()) };
        let off = if measured == 0.0 { None } else { Some((measured - est).abs() / measured.abs()) };
        let gap = json!({
            "from": est_rung,
            "to": rung,
            "estimate": {"key": est_key, "value": &estimate.value, "unit": &estimate.unit},
            "measured": {"key": measured_key, "value": value, "unit": unit},
            "off": off,
        });
        let key = format!("rung-gap/{}", measured_key.replacen('/', ".", 1));
        self.store.put_entry(order_id, "tests", &key, &gap, Put::by("factory"))?;
        Ok(())
    }

    /// The newest visible entry under this key on any page (a checked estimate may sit on any page).
    fn find_latest(&self, order_id: &str, key: &str) -> Result<Option<Entry>> {
        for page in PAGES {
            if let Some(e) = self.store.latest(order_id, page, key)? {
                return Ok(Some(e));
            }
        }
        Ok(None)
    }

    /// A request of the blueprint is done once every task it names has posted (DESIGN 4.8). One that names no task is left.
    pub(crate) fn finish_planned(&self, order_id: &str) -> Result<()> {
        let graph = self.graph(order_id)?;
        let states = self.states(order_id)?;
        for e in self.store.entries(order_id, "requests", Find::default())? {
            let Some(obj) = e.value.as_object() else { continue };
            if obj.get("status").and_then(Value::as_str) != Some("planned") {
                continue;
            }
            let tasks: Vec<&str> = list_of(&e.value, "tasks").iter()
                .filter_map(Value::as_str)
                .filter(|t| graph.tasks.contains_key(*t))
                .collect();
            // a question that sent a finished task back is answered by its next post, not by the one it had already
            let sent = e.value["sent"] == true;
            let posted = !tasks.is_empty()
                && tasks.iter().all(|t| states.get(*t).is_some_and(|st| if sent { is_done(st) } else { st.result_version >= 1 }));
            if posted {
                self.store.put_entry(order_id, "requests", &e.key, &with_status(obj, "done"), Put::by("factory"))?;
            }
        }
        Ok(())
    }

    /// A lab task's first post answers its requests: the requests page shows them as done.
    fn finish_requests(&self, order_id: &str, d: &TaskDef) -> Result<()> {
        for key in &d.req {
            let Some(e) = self.store.latest(order_id, "requests", key)? else { continue };
            let Some(obj) = e.value.as_object() else { continue };
            if obj.get("status").and_then(Value::as_str) != Some("done") {
                self.store.put_entry(order_id, "requests", key, &with_status(obj, "done"), Put::by(&d.id))?;
            }
        }
        Ok(())
    }

    fn refuse_page(&self, order_id: &str, task_id: &str, page: &str) -> Result<()> {
        let text = format!("{task_id} tried to write to the {page} page, which it does not own. The write was refused.");
        self.note(order_id, "error", text, Some(task_id))?;
        Ok(())
    }
}

/// `obj.get(key)` as text, the way `str()` shows it; None when the key is missing or false (Python's `value or None`).
fn truthy_text(obj: &Value, key: &str) -> Option<String> {
    obj.get(key).filter(|v| py::truthy(v)).map(py::str_of)
}

/// `obj[key]` as text: KeyError when the key is missing.
fn required(obj: &Value, key: &str) -> Result<String> {
    obj.get(key).map(py::str_of).ok_or_else(|| Error::not_found(key))
}

/// A list under a key: empty when it is missing, null or not a list (Python's `obj.get(key) or []`).
pub(crate) fn list_of<'a>(obj: &'a Value, key: &str) -> &'a [Value] {
    obj.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice)
}

/// The text of a value that should be a name: the text itself, empty for anything else.
pub(crate) fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// `obj.get(key, "")` as a name: empty when missing.
pub(crate) fn name_of(obj: &Value, key: &str) -> String {
    obj.get(key).map(text_of).unwrap_or_default()
}

/// `str(obj.get(key, ""))`: what the key shows as text, empty when it is missing.
pub(crate) fn field(obj: &Value, key: &str) -> String {
    obj.get(key).map(py::str_of).unwrap_or_default()
}

/// A copy of a page value with its status changed (Python's `{**value, "status": status}`).
fn with_status(obj: &Map<String, Value>, status: &str) -> Value {
    let mut out = obj.clone();
    out.insert("status".into(), json!(status));
    Value::Object(out)
}

/// A band [low, high] of two numbers with low <= high, or None (DESIGN 5.5 band).
fn band_of(raw: Option<&Value>) -> Option<(f64, f64)> {
    let [low, high] = raw?.as_array()?.as_slice() else { return None };
    let (low, high) = (low.as_f64()?, high.as_f64()?);
    (low <= high).then_some((low, high))
}

fn rung_index(rung: &str) -> Option<usize> {
    RUNGS.iter().position(|r| *r == rung)
}

/// The rung a number is kept at (DESIGN 5.5 Library): its own rung or a lower one, and ref only for a ref task.
pub(crate) fn rung_for(d: &TaskDef, claimed: Option<&str>) -> Option<String> {
    let Some(own) = d.rung.as_deref() else { return claimed.map(String::from) };
    let Some(claimed) = claimed else { return Some(own.to_string()) };
    let allowed: &[&str] = if own == "ref" {
        &["ref", "guess", "model"]
    } else if let Some(i) = RUNG_CHAIN.iter().position(|r| *r == own) {
        &RUNG_CHAIN[..=i]
    } else {
        &RUNGS
    };
    Some(if allowed.contains(&claimed) { claimed } else { own }.to_string())
}
