//! What only a person or the foundry can do (DESIGN §4.9, §4.10).

use crate::Engine;
use crate::core::{default_page, moving, same, task_of};
use crate::post::Landing;
use crate::requests::Journal;
use factory_core::contracts::{FOUNDRY_LEASE, RESERVED_NAMES, Status, Step, TaskState};
use factory_core::store::{Find, Put};
use factory_core::util::now;
use factory_core::{Error, Result, py};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use std::path::Path;

/// The layout files: the foundry must show a checksum of each (the same list as the foundry adapter in `agents`).
const LAYOUT_SUFFIXES: [&str; 3] = [".gds", ".gds2", ".oas"];

/// The line a signature writes to the log. Two signatures have their own words.
fn sign_message(task_id: &str) -> String {
    match task_id {
        "sign-access" => "sign-access was signed by a person. The process kits and tool licences arrive.".into(),
        "sign-tapeout" => "sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked.".into(),
        _ => format!("{task_id} was signed by a person."),
    }
}

/// A task has posted (its result version is 1 or more).
fn posted(states: &IndexMap<String, TaskState>, task_id: &str) -> bool {
    states.get(task_id).is_some_and(|s| s.result_version >= 1)
}

/// Every 64-digit hex word in the text, in lower case (Python's `\b[0-9a-fA-F]{64}\b`).
fn checksum_words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_lowercase)
        .collect()
}

/// The first line of a report, as Python's `report.strip().splitlines()[0]` (empty when there is none).
fn first_line(report: &str) -> &str {
    let breaks = ['\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}'];
    report.trim().split(breaks).next().unwrap_or("")
}

/// A file a layout file: its name ends in one of LAYOUT_SUFFIXES, in any capitals.
fn is_layout(name: &str) -> bool {
    let suffix = Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
    suffix.is_some_and(|s| LAYOUT_SUFFIXES.contains(&s.as_str()))
}

impl Engine {
    /// What a signature of this task covers: each need's version, summary, numbers and files (DESIGN 5.5 P).
    pub fn covers(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> {
        let _lock = self.store.lock();
        self.refresh(order_id)?;
        let graph = self.graph(order_id)?;
        let states = self.states(order_id)?;
        let mut out = Vec::new();
        for need in &task_of(&graph, task_id)?.needs {
            let nd = task_of(&graph, need)?;
            let summary = match default_page(nd) {
                Some(page) => self.store.latest(order_id, page, &format!("{need}/summary"))?,
                None => None,
            };
            let decided = self.decisions(order_id, need)?;
            let version = states.get(need).ok_or_else(|| Error::not_found(need))?.result_version;
            let decision = decided.last().map(|newest| {
                let pick = |k: &str| newest.get(k).cloned().unwrap_or(Value::Null);
                json!({"question": pick("question"), "choice": pick("choice"), "argument": pick("argument"),
                       "tripwire": pick("tripwire")})
            });
            out.push(json!({"task": need, "name": nd.name, "version": version, "decisions": decided.len(),
                            "summary": summary.map_or(json!(""), |e| e.value),
                            "numbers": self.need_numbers(order_id, need)?,
                            "files": self.need_files(order_id, need)?,
                            "decision": decision}));
        }
        Ok(out)
    }

    /// The numbers a task posted, as [{"name","value","unit","rung"}] (its own keys only).
    fn need_numbers(&self, order_id: &str, need: &str) -> Result<Vec<Value>> {
        let graph = self.graph(order_id)?;
        let prefix = format!("{need}/");
        let mut out = Vec::new();
        for page in &task_of(&graph, need)?.writes {
            if page == "journal" {
                continue;
            }
            let find = Find { author: Some(need), ..Default::default() };
            for e in self.store.entries(order_id, page, find)? {
                let Some(name) = e.key.strip_prefix(&prefix) else { continue };
                if name.is_empty() || RESERVED_NAMES.contains(&name) || name.contains('/') {
                    continue;
                }
                out.push(json!({"name": name, "value": e.value, "unit": e.unit, "rung": e.rung}));
            }
        }
        Ok(out)
    }

    /// The artifacts of a need as [{"task","name","sha256"}]: none when it has no home page or no files.
    fn need_files(&self, order_id: &str, need: &str) -> Result<Vec<Value>> {
        let graph = self.graph(order_id)?;
        let Some(home) = default_page(task_of(&graph, need)?) else { return Ok(Vec::new()) };
        let Some(e) = self.store.latest(order_id, home, &format!("{need}/artifacts"))? else { return Ok(Vec::new()) };
        if !e.value.is_object() {
            return Ok(Vec::new());
        }
        let files = e.value["files"].as_array().into_iter().flatten();
        Ok(files.map(|f| json!({"task": need, "name": f["name"], "sha256": f["sha256"]})).collect())
    }

    /// A person signs a person task, once its inputs are done (DESIGN §4.9). The signer's name is required.
    /// `seen` is {need: version} and `seen_decisions` {need: number of council decisions} as the person read them;
    /// None skips the check (DESIGN 5.5 P).
    pub fn sign(&self, order_id: &str, task_id: &str, signer: &str, note: &str, seen: Option<&IndexMap<String, i64>>,
                seen_decisions: Option<&IndexMap<String, i64>>) -> Result<()> {
        let signer = signer.trim();
        if signer.is_empty() {
            return Err(Error::invalid("A signature needs a name."));
        }
        self.change(order_id, || {
            self.refresh(order_id)?;
            let graph = self.graph(order_id)?;
            let d = task_of(&graph, task_id)?;
            let st = self.state(order_id, task_id)?;
            if d.kind != "person" {
                return Err(Error::invalid(format!("{task_id} is not a person task. Only a person signs.")));
            }
            if st.status != Status::Person {
                let states = self.states(order_id)?;
                let open_lock = d.needs.iter().all(|n| posted(&states, n));
                if open_lock && st.status == Status::Blocked {
                    if let Some(n) = moving(&graph, &states, task_id).first() {
                        let text = if posted(&states, n) {
                            format!("{n} is rerunning. Sign once it posts again.")
                        } else {
                            format!("{n} has not posted yet. Sign once it has.")
                        };
                        return Err(Error::invalid(text));
                    }
                }
                return Err(Error::invalid(format!("{task_id} is not waiting for a signature.")));
            }
            let covers = self.current_versions(order_id, task_id)?;
            if let Some(seen) = seen {
                // the person signs what they read: a need posted again since then stops the signature
                for n in &d.needs {
                    if seen.get(n) != covers.get(n) {
                        return Err(Error::invalid(format!("{n} was posted again while you were reading. \
                                                           Look at what changed, then sign.")));
                    }
                }
            }
            if let Some(seen) = seen_decisions {
                for n in &d.needs {
                    let count = self.decisions(order_id, n)?.len() as i64;
                    if seen.get(n).copied() != Some(count) {
                        return Err(Error::invalid(format!("The council decided again about {n} while you were reading. \
                                                           Read its decision, then sign.")));
                    }
                }
            }
            let mut files = Vec::new();
            for n in &d.needs {
                files.extend(self.need_files(order_id, n)?);
            }
            let key = format!("{task_id}/signature");
            let prev = self.store.latest(order_id, "orders", &key)?;
            let covers_value = json!(covers);
            let same_as_before = prev.as_ref().is_some_and(|p| {
                same(&p.value["covers"], &covers_value) && p.value["signer"].as_str() == Some(signer)
            });
            let value = json!({"signer": signer, "note": note, "signed_at": now(), "covers": covers_value, "files": files});
            self.store.put_entry(order_id, "orders", &key, &value, Put::by("person"))?;
            // the signature entry is always stored; dependents are reached only if what is signed changed
            let changed = !same_as_before || st.result_version == 0;
            self.land(order_id, task_id, Landing {
                used: &covers,
                changed,
                kind: "sign",
                message: &sign_message(task_id),
                loop_id: None,
                data: json!({}),
                attempt_id: None,
            })
        })
    }

    /// The files went to the foundry. The lease becomes the foundry's: no expiry, the loop is free.
    pub fn foundry_wait(&self, order_id: &str, task_id: &str, loop_id: &str) -> Result<()> {
        self.change(order_id, || {
            self.refresh(order_id)?;
            self.require_lease(order_id, task_id, loop_id)?;
            let mut st = self.state(order_id, task_id)?;
            st.lease = Some(FOUNDRY_LEASE.into());
            st.lease_expires = None;
            st.step = Step::Foundry;
            st.progress = None;
            self.store.save_state(&st)?;
            self.mark(order_id);
            let text = format!("The files for {task_id} went to the foundry. The loop is free.");
            self.note_with(order_id, "foundry", text, Some(task_id), Some(loop_id), json!({}))?;
            self.refresh(order_id)
        })
    }

    /// Finishes the order's latest still-running foundry attempt: outcome pass or fail, summary = first line.
    fn close_foundry_attempt(&self, order_id: &str, accepted: bool, report: &str) -> Result<()> {
        let attempts = self.store.attempts(order_id, None)?;
        let running = attempts.iter().rev().find(|a| a.role == "foundry" && a.outcome == "running");
        let Some(a) = running else { return Ok(()) };
        let Some(id) = a.id else { return Ok(()) };
        let outcome = if accepted { "pass" } else { "fail" };
        self.store.finish_attempt(id, outcome, a.cost_usd, first_line(report))
    }

    /// The files a person signed for this outside task: [{"task","name","sha256"}] from its signatures.
    fn signed_files(&self, order_id: &str, task_id: &str) -> Result<Vec<Value>> {
        let graph = self.graph(order_id)?;
        let mut out = Vec::new();
        for need in &task_of(&graph, task_id)?.needs {
            if task_of(&graph, need)?.kind != "person" {
                continue;
            }
            let Some(e) = self.store.latest(order_id, "orders", &format!("{need}/signature"))? else { continue };
            if e.value.is_object() {
                out.extend(e.value["files"].as_array().cloned().unwrap_or_default());
            }
        }
        Ok(out)
    }

    /// Checks the checksums the foundry shows against the signed files (DESIGN 5.5 P). Returns what was found.
    ///
    /// Every 64-digit hex string in the text is one checksum. Each must be a signed file's, and each signed layout
    /// file must have one. ValueError in plain words when not.
    fn checksums_shown(&self, order_id: &str, task_id: &str, checksums: Option<&str>, none_shown: bool) -> Result<String> {
        let shown = checksum_words(checksums.unwrap_or(""));
        if shown.is_empty() {
            if none_shown {
                return Ok("the foundry showed none".into());
            }
            return Err(Error::invalid("Paste the checksums the foundry shows, or say that it shows none."));
        }
        let signed = self.signed_files(order_id, task_id)?;
        let signed_sha: Vec<&str> = signed.iter().filter_map(|f| f["sha256"].as_str()).collect();
        for h in &shown {
            if !signed_sha.contains(&h.as_str()) {
                return Err(Error::invalid(format!("The foundry holds a file that was not signed: {}…", py::head(h, 12))));
            }
        }
        for f in &signed {
            let name = f["name"].as_str().unwrap_or("");
            let sha = f["sha256"].as_str().unwrap_or("");
            if is_layout(name) && !shown.iter().any(|h| h == sha) {
                return Err(Error::invalid(format!("The foundry shows no checksum for {name}.")));
            }
        }
        Ok("all equal the signed ones".into())
    }

    /// The foundry's answer. Accepted posts; rejected reopens finish-gdsii and the outside task's needs.
    ///
    /// On the manual foundry an accepted answer is checked against the signed checksums first (ValueError if not).
    pub fn foundry_result(&self, order_id: &str, task_id: &str, accepted: bool, report: &str, checksums: Option<&str>,
                          none_shown: bool) -> Result<()> {
        self.change(order_id, || {
            self.refresh(order_id)?;
            let mut st = self.state(order_id, task_id)?;
            if st.status != Status::Active || st.lease.as_deref() != Some(FOUNDRY_LEASE) {
                return Err(Error::invalid(format!("{task_id} is not at the foundry.")));
            }
            let graph = self.graph(order_id)?;
            let shown = if accepted && self.order_settings(order_id)?.foundry == "manual" {
                Some(self.checksums_shown(order_id, task_id, checksums, none_shown)?)
            } else {
                None
            };
            self.close_foundry_attempt(order_id, accepted, report)?;
            self.mark(order_id);
            if accepted {
                let mut value = json!({"accepted": true, "report": report});
                if let Some(found) = shown {
                    value["checksums"] = json!(found);
                }
                let inputs = self.provenance(order_id, task_id)?;
                let put = Put { author: task_id, inputs: &inputs, ..Default::default() };
                let (_, wrote) = self.store.put_entry(order_id, "orders", &format!("{task_id}/accepted"), &value, put)?;
                let changed = wrote || st.result_version == 0;
                return self.land(order_id, task_id, Landing {
                    used: &st.claim_inputs,
                    changed,
                    kind: "foundry",
                    message: "The foundry accepted the files.",
                    loop_id: None,
                    data: json!({}),
                    attempt_id: None,
                });
            }
            st.lease = None;
            st.lease_expires = None;
            st.progress = None;
            (st.status, st.step) = (Status::Ready, Step::Ready);
            st.run_open = false;
            st.last_outcome = Some("fail".into());
            self.store.save_state(&st)?;
            self.write_journal(order_id, task_id, report, Journal { kind: "case", ..Default::default() })?;
            let cases = Find { prefix: Some("finish-gdsii/case/"), ..Default::default() };
            let n = self.store.entries(order_id, "tests", cases)?.len() + 1;
            let case = json!({"case": report, "from": task_id});
            self.store.put_entry(order_id, "tests", &format!("finish-gdsii/case/{n}"), &case, Put::by("factory"))?;
            let why = json!({"by": task_id, "question": "The foundry rejected the files.", "choice": "", "argument": report,
                             "ruler": null});
            let mut reopen = IndexSet::from(["finish-gdsii".to_string()]);
            reopen.extend(task_of(&graph, task_id)?.needs.iter().cloned());
            for tid in &reopen {
                let mut tst = self.state(order_id, tid)?;
                self.reopen_one(order_id, &mut tst, &why)?;
            }
            let text = "The foundry rejected the files. finish-gdsii reopens with the foundry's report as a new test.";
            self.note_with(order_id, "foundry", text, Some(task_id), None, json!({}))?;
            self.refresh(order_id)
        })
    }
}
