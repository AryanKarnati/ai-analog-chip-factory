//! Requests become lab tasks, and the journal (DESIGN §4.8, §3.1).

use crate::Engine;
use crate::core::{LABS_PER_TASK, default_page, deps, is_done, request_number, task_of, title_key};
use crate::sha1::sha1_hex;
use factory_core::blueprint::Graph;
use factory_core::contracts::{Entry, Status, Step, TaskDef, TaskState};
use factory_core::store::{Find, Put};
use factory_core::{Error, Result, py};
use serde_json::{Value, json};

/// How often one task's questions may send another task back that had posted already. After that they are only linked.
const QUESTIONS_PER_PAIR: usize = 2;

/// What a journal entry holds besides its text.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Journal<'a> {
    /// "finding", "case", "council", "tripwire" ...
    pub kind: &'a str,
    pub rerun: Option<&'a str>,
    pub tripwire: Option<&'a str>,
}

/// The tools a lab task gets by the kind of its request. A tool or a test gets none.
fn lab_tools(kind: &str) -> &'static [&'static str] {
    match kind {
        "block" => &["spice-optimize", "run-corners"],
        "answer" => &["search-papers"],
        _ => &[],
    }
}

/// The number of a request key made by the factory ("Q-24" is 24), or None for any other key.
fn asked_number(key: &str) -> Option<i64> {
    let digits = key.strip_prefix("Q-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

impl Engine {
    /// Turns a request into a dynamic lab task, or into a link when made_by names a task that makes it. Returns its key.
    pub fn open_request(&self, order_id: &str, from_task: &str, kind: &str, title: &str, detail: &str, made_by: Option<&str>) -> Result<String> {
        self.change(order_id, || {
            let graph = self.graph(order_id)?;
            let requester = task_of(&graph, from_task)?.clone();
            let wanted = title_key(title);
            let existing = self.store.entries(order_id, "requests", Find::default())?;
            for e in &existing {
                let old = e.value.get("title").map(py::str_of).unwrap_or_default();
                if e.value.is_object() && title_key(&old) == wanted {
                    return Ok(e.key.clone());
                }
            }
            let mut nums: Vec<i64> = existing.iter().filter_map(|e| asked_number(&e.key)).collect();
            nums.extend(self.blueprint.req_ids().iter().map(|r| request_number(r)));
            let nn = nums.iter().copied().max().unwrap_or(0) + 1;
            let key = format!("Q-{nn:02}");
            let maker = graph.tasks.get(made_by.unwrap_or("").trim());
            let value = json!({"kind": kind, "title": title, "detail": detail});
            if let Some(maker) = maker.filter(|m| m.id != from_task && (m.kind == "make" || m.kind == "lab")) {
                self.ask_task(order_id, &graph, &requester, maker, &key, &value)?;
                return Ok(key);
            }
            let lab_id = format!("lab-q{nn}");
            let labs = existing
                .iter()
                .filter(|e| e.value.get("from_task").and_then(Value::as_str) == Some(from_task))
                .filter(|e| e.value.get("lab_task").is_some_and(py::truthy))
                .count();
            let full = labs >= LABS_PER_TASK;
            let noted = requester.kind == "lab" || full;
            let value = json!({"kind": kind, "title": title, "detail": detail, "from_task": from_task,
                               "status": if noted { "noted" } else { "open" },
                               "lab_task": if noted { Value::Null } else { json!(lab_id) }});
            self.store.put_entry(order_id, "requests", &key, &value, Put::by(from_task))?;
            if noted {
                let msg = if full {
                    format!("{from_task} asked for {title}. It already has {LABS_PER_TASK} lab tasks, so this is only noted on \
                             the requests page.")
                } else {
                    format!("{from_task} asked for {title}. It is noted on the requests page.")
                };
                self.note_with(order_id, "request", msg, Some(from_task), None, json!({"request": key}))?;
                return Ok(key);
            }
            let tools = lab_tools(kind);
            let blocks = kind == "block";
            let has = |id: &str| graph.tasks.contains_key(id);
            let mut writes = owned(&["library", "journal"]);
            if kind == "tool" || tools.iter().any(|t| self.blueprint.maker_tools.contains(*t)) {
                writes.push("tools".into());
            }
            let lab = TaskDef {
                id: lab_id.clone(),
                name: format!("Lab: {title}"),
                stage: requester.stage.clone(),
                lane: requester.lane.clone(),
                flow: requester.flow,
                kind: "lab".into(),
                needs: if blocks && has("sign-access") { owned(&["sign-access"]) } else { vec![] },
                uses: if blocks && has("pick-process") { owned(&["pick-process"]) } else { vec![] },
                rung: if blocks { Some("spice".into()) } else { requester.rung.clone() },
                oracle: owned(&["inside a band", "judgment"]),
                makes: detail.into(),
                test: Some(format!("A checker from another model family confirms the {kind} does what the request asks: {detail}")),
                reads: owned(&["requests", "journal", "library", "tools"]),
                writes,
                tools: owned(tools),
                req: vec![key.clone()],
                dynamic: true,
                ..Default::default()
            };
            self.store.add_order_task(order_id, &lab)?;
            let settings = self.order_settings(order_id)?;
            let fresh = TaskState { cap_usd: settings.cap_usd, max_tries: settings.max_tries, ..TaskState::new(order_id, &lab_id) };
            self.store.save_state(&fresh)?;
            let mut asker = self.state(order_id, from_task)?;
            if !asker.extra_uses.contains(&lab_id) {
                asker.extra_uses.push(lab_id.clone());
                self.store.save_state(&asker)?;
            }
            self.forget_graph(order_id);
            self.mark(order_id);
            let text = format!("{from_task} asked for {title}. It becomes {lab_id}.");
            self.note_with(order_id, "request", text, Some(from_task), None, json!({"request": key, "lab": lab_id}))?;
            self.refresh(order_id)?;
            Ok(key)
        })
    }

    /// A request for what another task of the order makes already: the two are linked, and no lab task starts. When
    /// the other task stands on the one that asked, they would wait for each other: then it is only noted.
    fn ask_task(&self, order_id: &str, graph: &Graph, requester: &TaskDef, maker: &TaskDef, key: &str, value: &Value)
        -> Result<()> {
        let circle = graph.before(&maker.id).contains(&requester.id);
        // it read what the other one posted, and asks all the same: that one has to do more, not only to be read again (F25)
        let known = deps(graph, &requester.id)?.contains(&maker.id) && is_done(&self.state(order_id, &maker.id)?);
        let sent = !circle && known && self.sent_questions(order_id, &requester.id, &maker.id)? < QUESTIONS_PER_PAIR;
        let mut entry = value.as_object().cloned().unwrap_or_default();
        entry.insert("from_task".into(), json!(requester.id));
        entry.insert("status".into(), json!(if circle { "noted" } else { "planned" }));
        entry.insert("lab_task".into(), Value::Null);
        entry.insert("tasks".into(), json!([maker.id]));
        if sent {
            entry.insert("sent".into(), json!(true));
        }
        self.store.put_entry(order_id, "requests", key, &Value::Object(entry), Put::by(&requester.id))?;
        if !circle && !deps(graph, &requester.id)?.contains(&maker.id) {
            let mut st = self.state(order_id, &requester.id)?;
            st.extra_uses.push(maker.id.clone());
            self.store.save_state(&st)?;
            self.forget_graph(order_id);
        }
        self.mark(order_id);
        let title = value["title"].as_str().unwrap_or("");
        let ask = format!("{} asked for {title}.", requester.id);
        if sent {
            let why = json!({"by": requester.id, "question": format!("{} asks: {title}", requester.id), "choice": "",
                             "argument": value["detail"], "ruler": null});
            let mut st = self.state(order_id, &maker.id)?;
            self.reopen_one(order_id, &mut st, &why)?;
        }
        let text = if sent {
            format!("{ask} {} had posted already, so it is sent back with the question.", maker.id)
        } else if circle {
            format!("{ask} {} makes it from {}'s own result, so it is noted on the requests page.", maker.id, requester.id)
        } else {
            format!("{ask} {} makes it, so {} runs again on what {} posts.", maker.id, requester.id, maker.id)
        };
        self.note_with(order_id, "request", text, Some(&requester.id), None, json!({"request": key, "made_by": maker.id}))?;
        self.refresh(order_id)
    }

    /// How many questions of one task have sent the other one back.
    fn sent_questions(&self, order_id: &str, from_task: &str, maker: &str) -> Result<usize> {
        let asked = self.store.entries(order_id, "requests", Find::default())?;
        Ok(asked.iter().filter(|e| e.value["sent"] == true && e.value["from_task"] == from_task && e.value["tasks"] == json!([maker])).count())
    }

    /// True for a lab task that a request made and that has not posted yet: no result stands on it, so the order can
    /// go on without it (DESIGN §4.8). A task of the blueprint is never optional.
    pub fn optional(&self, order_id: &str, task_id: &str) -> Result<bool> {
        let _lock = self.store.lock();
        Ok(self.task_def(order_id, task_id)?.dynamic && self.state(order_id, task_id)?.result_version == 0)
    }

    /// The council lets a requested lab task go. It counts as done, its request says why, and the task that asked
    /// loses the link and keeps the result it has. Called inside the caller's lock and transaction.
    pub(crate) fn end_lab(&self, order_id: &str, d: &TaskDef, argument: &str) -> Result<()> {
        let mut st = self.state(order_id, &d.id)?;
        st.result_version = 1;
        (st.status, st.step) = (Status::Ready, Step::Ready); // refresh derives DONE
        (st.lease, st.lease_expires, st.progress, st.approach_hint) = (None, None, None, None);
        (st.stale, st.restart, st.run_open) = (false, false, false);
        st.reopened = Vec::new();
        st.reopened_read = 0;
        st.errors = 0;
        self.store.save_state(&st)?;
        for mut other in self.store.list_states(order_id)? {
            if let Some(pos) = other.extra_uses.iter().position(|t| t == &d.id) {
                other.extra_uses.remove(pos);
                other.inputs.shift_remove(&d.id);
                other.claim_inputs.shift_remove(&d.id);
                self.store.save_state(&other)?;
            }
        }
        self.forget_graph(order_id);
        let page = default_page(d).ok_or_else(|| Error::other(format!("{} has no page to write to.", d.id)))?;
        let summary = json!(format!("Not made. The council let this request go: {argument}"));
        self.store.put_entry(order_id, page, &format!("{}/summary", d.id), &summary, Put::by(&d.id))?;
        for key in &d.req {
            let Some(e) = self.store.latest(order_id, "requests", key)? else { continue };
            if let Some(mut value) = e.value.as_object().cloned() {
                value.insert("status".into(), json!("noted"));
                value.insert("let_go".into(), json!(argument));
                self.store.put_entry(order_id, "requests", key, &Value::Object(value), Put::by("council"))?;
            }
        }
        Ok(())
    }

    /// What a task asked for, one line each, oldest first: "Q-24: <title> (<the task that makes it>, <its status
    /// now>)", "(noted)" for a request nobody works on, or why the council let it go.
    pub fn asked_for(&self, order_id: &str, task_id: &str) -> Result<Vec<String>> {
        let _lock = self.store.lock();
        let mut mine: Vec<Entry> = self
            .store
            .entries(order_id, "requests", Find::default())?
            .into_iter()
            .filter(|e| e.value.get("from_task").and_then(Value::as_str) == Some(task_id))
            .collect();
        mine.sort_by_key(|e| request_number(&e.key));
        let mut lines = Vec::new();
        for e in &mine {
            let title = e.value.get("title").map(py::str_of).unwrap_or_default();
            if let Some(let_go) = e.value.get("let_go").filter(|v| !v.is_null()) {
                lines.push(format!("{}: {title} (the council let it go: {})", e.key, py::str_of(let_go)));
                continue;
            }
            let maker = e
                .value
                .get("lab_task")
                .filter(|v| py::truthy(v))
                .or_else(|| e.value.get("tasks").and_then(Value::as_array).and_then(|t| t.first()))
                .filter(|v| !v.is_null());
            let noted = e.value.get("status").and_then(Value::as_str) == Some("noted");
            match maker {
                Some(maker) if !noted => {
                    let name = py::str_of(maker);
                    let status = self.state(order_id, &name)?.status;
                    lines.push(format!("{}: {title} ({name}, {status})", e.key));
                }
                _ => lines.push(format!("{}: {title} (noted)", e.key)),
            }
        }
        Ok(lines)
    }

    /// One journal entry per text: the same text merges and counts up. Called inside the caller's transaction.
    pub(crate) fn write_journal(&self, order_id: &str, task_id: &str, text: &str, how: Journal) -> Result<Entry> {
        let digest = sha1_hex(format!("{}\n{text}", how.kind).as_bytes());
        let key = format!("{task_id}/{}", digest.get(..10).unwrap_or(&digest));
        let count = match self.store.latest(order_id, "journal", &key)? {
            Some(prev) => prev.value.get("count").and_then(Value::as_i64).unwrap_or(1) + 1,
            None => 1,
        };
        let tries = self.state(order_id, task_id)?.tries;
        let mut value = json!({"text": text, "kind": how.kind, "count": count, "try": tries});
        if let Some(rerun) = how.rerun.filter(|r| !r.is_empty()) {
            value["rerun"] = json!(rerun);
        }
        if let Some(tripwire) = how.tripwire {
            value["tripwire"] = json!(tripwire);
        }
        let (entry, _) = self.store.put_entry(order_id, "journal", &key, &value, Put::by(task_id))?;
        Ok(entry)
    }

    pub fn journal(&self, order_id: &str, task_id: &str, text: &str, kind: &str) -> Result<Entry> {
        self.change(order_id, || self.write_journal(order_id, task_id, text, Journal { kind, ..Default::default() }))
    }
}
