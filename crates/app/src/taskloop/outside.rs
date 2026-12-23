//! OUTSIDE: the signed files go to the foundry (DESIGN §5.3, §5.5 P, T).

use super::files::{copy, dump, rel_name, reset, walk};
use super::{Flow, Job, TaskLoop, short};
use factory_agents::foundry::FoundryAnswer;
use factory_core::contracts::{Attempt, Step};
use factory_core::py;
use factory_core::util::sha256_file;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io;
use std::path::Path;

pub(crate) const PREDICTIONS_CHANGED: &str = "The predictions changed after the signature.";
/// Something before the signature is being redone: the files are not sent (§5.5 T).
const NOT_SENT: &str = "Something before the signature is being redone, so the files were not sent to the foundry.";

impl TaskLoop {
    /// Bundles the signed files, checks them against the signed checksums, submits them to the foundry, and records the answer.
    /// A file that does not match is not submitted: the attempt fails with that report (§5.5 P). Nothing is submitted while a
    /// task before the signature is changing (§5.5 T).
    pub(crate) fn outside(&self, job: &Job) -> Flow<()> {
        let (oid, tid) = (job.oid(), job.tid());
        let number = self.engine.foundry_attempts(oid)? as i64 + 1;
        let bundle = self.runs_dir.join(oid).join("tasks").join(tid).join(format!("bundle-{number}"));
        job.run.beat(Some(Step::Foundry), Some(0.5))?;
        let signatures = self.build_bundle(job, &bundle)?;
        let tries = self.engine.state(oid, tid)?.tries;
        let workdir = bundle.display().to_string();
        let attempt = self.engine.store.start_attempt(&Attempt::new(oid, tid, tries, 0, "foundry", workdir))?;
        let producers: HashSet<String> = self.bundle_files(job)?.into_iter().map(|(producer, _)| producer).collect();
        let mut mismatch = signed_mismatch(&bundle, &signatures, &producers)?;
        if mismatch.is_none() && self.predictions(job, &signatures, &producers)?.1 {
            mismatch = Some(PREDICTIONS_CHANGED.to_string());
        }
        if let Some(text) = mismatch {
            self.engine.store.finish_attempt(attempt, "fail", 0.0, &text)?;
            job.run.stop();
            self.engine.foundry_wait(oid, tid, job.loop_id())?;
            self.engine.foundry_result(oid, tid, false, &text, None, false)?;
            return Ok(());
        }
        let foundry = (self.foundry)(&job.settings.foundry, Some(self.blueprint().sim()), job.settings.dryrun_seed)?;
        if !self.engine.holds_still(oid, tid)? {
            self.engine.store.finish_attempt(attempt, "expired", 0.0, NOT_SENT)?;
            self.let_go(job, NOT_SENT);
            return Ok(());
        }
        let answer = foundry.submit(oid, &bundle, number)?;
        job.run.stop();   // the foundry holds the lease from here: no heartbeats on the loop's lease
        let (status, report) = foundry_answer(&answer);
        if status == "pending" {
            self.engine.foundry_wait(oid, tid, job.loop_id())?;
            return Ok(());
        }
        let accepted = status == "accepted";
        let outcome = if accepted { "pass" } else { "fail" };
        self.engine.store.finish_attempt(attempt, outcome, 0.0, &short(&report, 500))?;
        self.engine.foundry_wait(oid, tid, job.loop_id())?;   // foundry_result only accepts a task at the foundry
        self.engine.foundry_result(oid, tid, accepted, &report, None, false)?;
        Ok(())
    }

    /// Copies the artifacts, adds signature.json, predictions.json and manifest.json (sha256 of every file). Returns the
    /// signatures. Each artifact keeps its path relative to its producing task: <task>/<file>, so two tasks' files with the
    /// same name never collide in the bundle.
    pub(crate) fn build_bundle(&self, job: &Job, bundle: &Path) -> Flow<Map<String, Value>> {
        reset(bundle)?;
        let order_dir = self.runs_dir.join(job.oid());
        for (producer, f) in self.bundle_files(job)? {
            let src = order_dir.join(path_text(&f));
            let Some(rel) = bundle_rel(&producer, &f) else { continue };
            if src.is_file() {
                copy(&src, &bundle.join(rel))?;
            }
        }
        let mut signatures = Map::new();
        for need in &job.task.needs {
            if let Some(entry) = self.engine.store.latest(job.oid(), "orders", &format!("{need}/signature"))? {
                signatures.insert(need.clone(), entry.value);
            }
        }
        dump(&bundle.join("signature.json"), &Value::Object(signatures.clone()))?;
        let producers: HashSet<String> = self.bundle_files(job)?.into_iter().map(|(producer, _)| producer).collect();
        let (predictions, _) = self.predictions(job, &signatures, &producers)?;
        // the locked numbers, before the manifest lists them (round 7)
        dump(&bundle.join("predictions.json"), &Value::Object(predictions))?;
        let mut manifest = Map::new();
        for path in walk(bundle, &|_: &Path| true) {
            let Ok(rel) = path.strip_prefix(bundle) else { continue };
            manifest.insert(rel.to_string_lossy().into_owned(), Value::String(sha256_file(&path)?));
        }
        dump(&bundle.join("manifest.json"), &Value::Object(manifest))?;
        Ok(signatures)
    }

    /// The numbers of the signed tasks that the bundle does not carry (predict-lock), as the signature covered them. Returns
    /// (predictions by task, whether one of them moved after the signature) (round 7).
    pub(crate) fn predictions(&self, job: &Job, signatures: &Map<String, Value>, producers: &HashSet<String>)
                   -> Flow<(Map<String, Value>, bool)> {
        let mut found = Map::new();
        let mut moved = false;
        for (need, sig) in signatures {
            let covered = sig["covers"].as_object();
            for entry in self.engine.covers(job.oid(), need)? {
                let Some(tid) = entry["task"].as_str() else { continue };
                if producers.contains(tid) {
                    continue;
                }
                let then = covered.and_then(|c| c.get(tid)).unwrap_or(&Value::Null);
                if then != &entry["version"] {
                    moved = true;
                    continue;
                }
                found.insert(tid.to_string(), json!({
                    "task": tid,
                    "version": entry["version"],
                    "summary": entry.get("summary").cloned().unwrap_or_else(|| json!("")),
                    "numbers": entry.get("numbers").cloned().unwrap_or_else(|| json!({})),
                }));
            }
        }
        Ok((found, moved))
    }

    /// (producing task, file) for finish-gdsii's artifacts, or the needs' artifacts when finish-gdsii is not in the order.
    fn bundle_files(&self, job: &Job) -> Flow<Vec<(String, Value)>> {
        let oid = job.oid();
        let producers: Vec<String> = if self.engine.task_defs(oid)?.contains_key("finish-gdsii") {
            vec!["finish-gdsii".to_string()]
        } else {
            job.task.needs.clone()
        };
        let mut files = Vec::new();
        for p in &producers {
            let Some(home) = self.engine.home_page(oid, p)?.filter(|h| !h.is_empty()) else { continue };
            let Some(entry) = self.engine.store.latest(oid, &home, &format!("{p}/artifacts"))? else { continue };
            if !entry.value.is_object() {
                continue;
            }
            let producer = entry.key.rsplit_once('/').map_or(entry.key.as_str(), |(head, _)| head).to_string();
            for f in entry.value["files"].as_array().into_iter().flatten().filter(|f| f.is_object()) {
                files.push((producer.clone(), f.clone()));
            }
        }
        Ok(files)
    }
}

/// (status, report) from a foundry answer. Anything unknown counts as rejected.
pub(crate) fn foundry_answer(answer: &FoundryAnswer) -> (String, String) {
    let status = match answer.status.as_str() {
        known @ ("accepted" | "rejected" | "pending") => known,
        _ => "rejected",
    };
    let report = match answer.report.trim() {
        "" => "The foundry gave no report.",
        text => text,
    };
    (status.to_string(), report.to_string())
}

/// `<producer>/<listed name>` (the name without a leading outputs/). Without a listed name, the stored path's tail: the
/// part after pages/<page>/. None when the name is empty, absolute or has '..'.
pub(crate) fn bundle_rel(producer: &str, f: &Value) -> Option<String> {
    let mut name = field_text(f, "name");
    if name.is_empty() {
        let parts: Vec<String> = Path::new(&path_text(f))
            .components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        if parts.len() >= 4 && parts[0] == "pages" {
            name = parts[3..].join("/");
        }
    }
    let rel = rel_name(&name)?;
    Some(format!("{producer}/{rel}"))
}

/// The report for the first signed file of a bundled producer that is missing from the bundle or has another checksum, or
/// None. Signed files of tasks the bundle does not carry (predictions, say) are not sent, so not checked.
pub(crate) fn signed_mismatch(bundle: &Path, signatures: &Map<String, Value>, producers: &HashSet<String>) -> io::Result<Option<String>> {
    for sig in signatures.values() {
        for f in sig["files"].as_array().into_iter().flatten().filter(|f| f.is_object()) {
            let task = field_text(f, "task");
            if !producers.contains(&task) {
                continue;
            }
            let name = field_text(f, "name");
            let path = bundle_rel(&task, &json!({ "name": name })).map(|rel| bundle.join(rel));
            let want = f.get("sha256").and_then(Value::as_str);
            let good = match path {
                Some(p) if p.is_file() => {
                    let got = sha256_file(&p)?;
                    Some(got.as_str()) == want
                }
                _ => false,
            };
            if !good {
                return Ok(Some(format!("{name} does not match the signed checksum.")));
            }
        }
    }
    Ok(None)
}

/// The text of a field as Python's `str(x or "")` gives it: "" when it is missing or falsy.
fn field_text(f: &Value, key: &str) -> String {
    match f.get(key) {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => String::new(),
    }
}

/// The stored path of a file as text (`str(f.get("path", ""))`).
fn path_text(f: &Value) -> String {
    f.get("path").map_or_else(String::new, py::str_of)
}
