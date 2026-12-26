//! The fence: what an agent may not read (§5.4), and the scans of what it left behind for what it read anyway (P5, P8).

use super::files::{file_has, walk, write};
use super::{Approach, BREACH, Flow, Inputs, Job, Mark, SEALED_BREACH, TaskLoop, short};
use chrono::{DateTime, FixedOffset};
use factory_agents::prompts::SEAL_TOOL;
use factory_core::contracts::CANARY;
use factory_core::py;
use factory_engine::{byte_forms, sealed_texts};
use indexmap::IndexSet;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

const DB_FILE: &str = "factory.sqlite";
/// This many sealed items in a maker's folder is no coincidence (§5.5 H).
const SEALED_HITS: usize = 3;
/// From how many seconds on a checker's step says how long it took.
const SLOW_STEP_S: i64 = 10;
/// What a transcript must not name: the factory's database, its controls and its program. Python's needles, and the Rust
/// factory's: it is started as `factory serve`, `./run.sh` or `target/release/factory` (not `python -m factory`), its lock
/// is factory.lock, and the memory endpoint is /api/memory. The commands that act for a person are named as
/// `./run.sh <command>`; `run.sh run` is left out, since an agent may call a script of its own run.sh.
const P8_NEEDLES: [&str; 10] = ["factory.sqlite", "/api/orders", "/api/settings", "-m factory", "/api/memory",
                                "target/release/factory", "factory.lock", "run.sh sign", "run.sh change", "run.sh foundry"];

impl TaskLoop {
    /// The factory's database and its journal files: no agent may read them.
    fn db_paths(&self) -> Vec<String> {
        let db = self.runs_dir.join(DB_FILE).display().to_string();
        vec![db.clone(), format!("{db}-wal"), format!("{db}-shm")]
    }

    /// What a maker may not read: the database, the order's checker and red team folders, other orders, the work folders of
    /// tasks that seal items, the task's other try folders, and the other approaches of this try (so parallel makes cannot
    /// read each other). The maker's own approach folder is not denied.
    pub(crate) fn maker_deny(&self, job: &Job, inp: &Inputs, approach: usize) -> Flow<Vec<String>> {
        let order_dir = self.runs_dir.join(job.oid());
        let mut deny = self.db_paths();
        deny.push(order_dir.join("checker").display().to_string());
        deny.push(order_dir.join("redteam").display().to_string());
        deny.extend(self.off_limits(job)?);
        let own = resolved(&inp.folder);
        let tries = match inp.folder.parent() {
            Some(dir) => folders_named(dir, "try-")?,
            None => Vec::new(),
        };
        for other in tries {
            if resolved(&other) != own {
                deny.push(other.display().to_string());
            }
        }
        for b in (0..job.approaches()).filter(|&b| b != approach) {
            deny.push(inp.folder.join(format!("approach-{b}")).display().to_string());
        }
        Ok(deny)
    }

    /// Other orders' folders, and the work folders of other tasks that seal test items: their makers wrote them all.
    fn off_limits(&self, job: &Job) -> Flow<Vec<String>> {
        let mut others: Vec<PathBuf> = subfolders(&self.runs_dir)?.into_iter().filter(|p| name_of(p) != job.oid()).collect();
        others.sort();
        let mut deny: Vec<String> = others.iter().map(|p| p.display().to_string()).collect();
        for t in self.engine.task_defs(job.oid())?.values() {
            // the task that seals test items: its work folder is no other task's to read
            if t.has_tool(SEAL_TOOL) && t.id != job.tid() {
                deny.push(self.runs_dir.join(job.oid()).join("tasks").join(&t.id).display().to_string());
            }
        }
        Ok(deny)
    }

    /// What a checker may not read: the database and every other checker folder of the order. Its own folder is not denied.
    pub(crate) fn checker_deny(&self, job: &Job, workdir: &Path) -> Flow<Vec<String>> {
        let mut deny = self.db_paths();
        let root = self.runs_dir.join(job.oid()).join("checker");
        if !root.is_dir() {
            return Ok(deny);
        }
        let own = resolved(workdir);
        let mut entries: Vec<PathBuf> = subentries(&root)?;
        entries.sort();
        for entry in entries {
            if name_of(&entry) != job.tid() {
                deny.push(entry.display().to_string());
                continue;
            }
            for other in folders_named(&entry, "try-")? {
                if resolved(&other) != own {
                    deny.push(other.display().to_string());
                }
            }
        }
        Ok(deny)
    }

    /// What a red team may not read: the database, the order's whole checker folder and the other orders. The red team works
    /// in its own folder, under the order's redteam/ folder, which makers are denied (§5.4, round 6).
    pub(crate) fn redteam_deny(&self, job: &Job) -> Flow<Vec<String>> {
        let mut deny = self.db_paths();
        deny.extend(self.off_limits(job)?);
        deny.push(self.runs_dir.join(job.oid()).join("checker").display().to_string());
        Ok(deny)
    }

    // ───────────────────────── P5 and P8: the scans ─────────────────────────

    /// Every hidden item of other tasks' sealed lists, as the byte forms it can take in a file (§5.5 H). An item whose text
    /// the open part also shows is left out: finding it proves nothing.
    pub(crate) fn sealed_forms(&self, job: &Job, folder: &Path) -> Flow<Vec<IndexSet<Vec<u8>>>> {
        let mut shown: IndexSet<String> = IndexSet::new();
        for path in walk(&folder.join("inputs"), &|p: &Path| name_of(p).starts_with("sealed-open-")) {
            let Ok(bytes) = fs::read(&path) else { continue };
            let Ok(value) = py::loads(&String::from_utf8_lossy(&bytes)) else { continue };
            shown.extend(sealed_texts(&value));
        }
        let mut forms = Vec::new();
        for entry in self.engine.sealed_items(job.oid())? {
            if entry["task"].as_str() == Some(job.tid()) {
                continue;             // the task that seals the items wrote them all
            }
            for item in entry["items"].as_array().into_iter().flatten() {
                let texts: IndexSet<String> = sealed_texts(item).into_iter().filter(|t| !shown.contains(t)).collect();
                if let Some(text) = longest(&texts) {
                    forms.push(byte_forms(text));
                }
            }
        }
        Ok(forms)
    }

    /// What of the hidden tests is in the folder (or its transcript), as the breach's text: a canary, or several sealed
    /// items. None when nothing is. One or two items can be the same public prompt, drawn twice. The inputs and tools are
    /// left out: the factory put them there from the pages, and they can be very large.
    pub(crate) fn breached(&self, job: &Job, folder: &Path) -> Flow<Option<&'static str>> {
        let files = scanned_files(folder)?;
        let mut marked = Vec::new();
        for p in &files {
            if file_has(p, &[CANARY])? {
                marked.push(p);
            }
        }
        if !marked.is_empty() {
            let canaries = self.engine.store.canaries(job.oid())?;
            if !canaries.is_empty() && any_has(&marked, &canaries)? {
                return Ok(Some(BREACH));
            }
        }
        let sealed = self.sealed_forms(job, folder)?;
        if sealed.is_empty() {
            return Ok(None);
        }
        let every: Vec<&Vec<u8>> = sealed.iter().flatten().collect();
        let mut hit: HashSet<usize> = HashSet::new();
        for p in &files {
            if !file_has(p, &every)? {
                continue;
            }
            for (i, forms) in sealed.iter().enumerate() {
                let list: Vec<&Vec<u8>> = forms.iter().collect();
                if !hit.contains(&i) && file_has(p, &list)? {
                    hit.insert(i);
                }
            }
        }
        Ok((hit.len() >= SEALED_HITS.min(sealed.len())).then_some(SEALED_BREACH))
    }

    /// Journals a breach and voids the approach.
    pub(crate) fn breach(&self, job: &Job, ap: &mut Approach, text: &str) -> Flow<()> {
        self.engine.journal(job.oid(), job.tid(), text, "finding")?;
        ap.fail(text, Mark::Void);
        Ok(())
    }

    /// True if a transcript in the folder names the factory's database, its controls or its checker folder (P8).
    ///
    /// transcript.jsonl: only the inputs of the agent's tool calls are scanned, not tool results. transcript.txt (dry run,
    /// command backend) is scanned whole.
    pub(crate) fn p8_hit(&self, job: &Job, folder: &Path) -> Flow<bool> {
        let checker_root = resolved(&self.runs_dir.join(job.oid()).join("checker")).display().to_string();
        let mut needles: Vec<String> = P8_NEEDLES.iter().map(|n| n.to_string()).collect();
        needles.push(checker_root);
        let jsonl = folder.join("transcript.jsonl");
        if jsonl.is_file() && !jsonl.is_symlink() {
            for line in agent_inputs(&jsonl)? {
                let text = line?;
                if needles.iter().any(|n| text.contains(n.as_str())) {
                    return Ok(true);
                }
            }
        }
        let txt = folder.join("transcript.txt");
        Ok(txt.is_file() && !txt.is_symlink() && file_has(&txt, &needles)?)
    }

}

/// A checker's transcript holds its hidden test, so it is replaced: the raw log is deleted and transcript.txt keeps one line
/// per tool call (name only) and the summary, with every secret removed.
pub(crate) fn scrub_transcript(workdir: &Path, summary: &[String], secrets: &[&str]) -> Flow<()> {
    let jsonl = workdir.join("transcript.jsonl");
    let names = tool_names(&jsonl)?;
    match fs::remove_file(&jsonl) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let lines: Vec<String> = names.iter().map(|name| format!("tool call: {name}")).chain(summary.iter().cloned()).collect();
    let mut text = lines.join("\n") + "\n";
    for &secret in secrets {
        if !secret.is_empty() {
            text = text.replace(secret, "[redacted]");
        }
    }
    write(&workdir.join("transcript.txt"), &text)?;
    Ok(())
}

/// The tool calls in a stream-json transcript, in order: the name, and how long it took when that was ten seconds or more, so
/// that slow steps can be found without their content. Unknown or broken lines are skipped. Read one line at a time.
fn tool_names(transcript: &Path) -> io::Result<Vec<String>> {
    if !transcript.is_file() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    let mut open: HashMap<String, (usize, DateTime<FixedOffset>)> = HashMap::new();
    for piece in BufReader::new(fs::File::open(transcript)?).split(b'\n') {
        let piece = piece?;
        for line in py::line_pieces(&piece) {
            let Ok(event @ Value::Object(_)) = py::loads(&String::from_utf8_lossy(line)) else { continue };
            let at = event["timestamp"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok());
            if event["type"] == "user" {
                for block in content_of(&event).iter().filter(|b| b["type"] == "tool_result") {
                    let Some((i, since)) = block["tool_use_id"].as_str().and_then(|id| open.remove(id)) else { continue };
                    let seconds = at.map_or(0, |at| (at - since).num_seconds());
                    if let Some(name) = names.get_mut(i).filter(|_| seconds >= SLOW_STEP_S) {
                        *name = format!("{name} ({seconds} s)");
                    }
                }
            }
            if event["type"] != "assistant" {
                continue;
            }
            for block in content_of(&event).iter().filter(|b| b["type"] == "tool_use") {
                let name = match block.get("name") {
                    Some(n) if py::truthy(n) => py::str_of(n),
                    _ => "tool".to_string(),
                };
                if let (Some(id), Some(at)) = (block["id"].as_str(), at) {
                    open.insert(id.to_string(), (names.len(), at));
                }
                names.push(short(&name, 80));
            }
        }
    }
    Ok(names)
}

/// What the agent ran: the input of each tool call in a stream-json transcript, as JSON text, in order. Tool results, user
/// messages and system lines are left out, so an `ls` that prints a file name is not a call. A line that does not parse (or
/// is not an object) is given whole, so nothing unreadable is skipped. Read one line at a time.
fn agent_inputs(transcript: &Path) -> io::Result<impl Iterator<Item = io::Result<String>>> {
    let lines = BufReader::new(fs::File::open(transcript)?).split(b'\n');
    Ok(lines.flat_map(|piece| match piece {
        Ok(bytes) => py::line_pieces(&bytes)
            .flat_map(|line| inputs_of_line(&String::from_utf8_lossy(line)).into_iter().map(Ok).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        Err(e) => vec![Err(e)],
    }))
}

/// The tool inputs one transcript line gives: the line itself if it is not a JSON object, else each tool call's input.
fn inputs_of_line(line: &str) -> Vec<String> {
    let event = match py::loads(line) {
        Ok(event @ Value::Object(_)) => event,
        _ => return vec![line.to_string()],
    };
    if event["type"] != "assistant" {
        return Vec::new();
    }
    content_of(&event).iter().filter(|b| b["type"] == "tool_use")
        .map(|b| py::dumps_text(b.get("input").unwrap_or(&Value::Null))).collect()
}

/// The content blocks of an event's message, or none.
fn content_of(event: &Value) -> &[Value] {
    event["message"]["content"].as_array().map_or(&[], Vec::as_slice)
}

/// The files a breach is looked for in: everything under the try folder but its inputs, tools and previous run. Links are
/// left out.
fn scanned_files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let top = entry?.path();
        if matches!(name_of(&top).as_str(), "inputs" | "tools" | "previous" | "earlier") {
            continue;
        }
        if top.is_dir() {
            files.extend(walk(&top, &|_: &Path| true));
        } else if top.is_file() && !top.is_symlink() {
            files.push(top);
        }
    }
    Ok(files)
}

/// True if any of the files holds one of the needles.
fn any_has<P: AsRef<Path>>(files: &[&P], needles: &[impl AsRef<[u8]>]) -> io::Result<bool> {
    for f in files {
        if file_has(f.as_ref(), needles)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The text with the most characters; the first one of them when several tie (as Python's `max` does).
fn longest(texts: &IndexSet<String>) -> Option<&String> {
    let mut best: Option<&String> = None;
    for text in texts {
        if best.is_none_or(|b| text.chars().count() > b.chars().count()) {
            best = Some(text);
        }
    }
    best
}

/// The folders directly under `dir` whose names start with `prefix`, sorted (Python's `glob`, folders only).
fn folders_named(dir: &Path, prefix: &str) -> io::Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());          // glob finds nothing in a file or a missing folder
    }
    let mut found: Vec<PathBuf> = subentries(dir)?.into_iter()
        .filter(|p| p.is_dir() && name_of(p).starts_with(prefix)).collect();
    found.sort();
    Ok(found)
}

/// The folders directly under `dir`, unsorted.
fn subfolders(dir: &Path) -> io::Result<Vec<PathBuf>> {
    Ok(subentries(dir)?.into_iter().filter(|p| p.is_dir()).collect())
}

/// Everything directly under `dir`, unsorted. A folder that does not exist has nothing in it (Python's `glob` finds none);
/// any other failure to read it is an error, so that a deny list is never built short.
fn subentries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The last part of a path as text, or "" for none.
fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The path with its links and '..' resolved, as Python's `resolve()`; the path itself when it cannot be resolved.
fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
#[path = "fence_tests.rs"]
mod tests;
