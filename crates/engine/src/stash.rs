//! Stashing (DESIGN §4.5, §5.5 H): an answer's files are hashed and copied to runs/<order> before the engine lock is taken,
//! and the items of a sealed test file are split, so that a hidden item never leaves in another file.

use crate::Engine;
use crate::core::{SEAL_MAX_BYTES, default_page, folder_inside, inside, same};
use crate::post::{field, list_of, name_of, text_of};
use crate::{holds_sealed, sealed_texts};
use factory_core::contracts::{NAME_RE, TaskDef};
use factory_core::py;
use factory_core::pyrandom::Random;
use factory_core::util::sha256_hex;
use factory_core::{Error, Result};
use indexmap::IndexSet;
use serde_json::{Map, Value, json};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A file kept under runs/<order>: its place there, its sha256 and its size.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub path: String,
    pub sha: String,
    pub bytes: u64,
}

/// What became of one listed file: its copy, a copy that holds a sealed item, a folder with too many files, or nothing
/// (absent or outside its folder).
#[derive(Debug, Clone)]
pub(crate) enum Copied {
    File(Stored),
    Sealed,
    Crowded,
    Missing,
}

/// A listed folder stands for the files in it, up to this many: every task that needs the work reads the whole list.
pub(crate) const FOLDER_MAX: usize = 500;

/// One items file that was sealed: the open copy kept for the tasks that may see it, and the hidden items with the draw
/// that split them.
#[derive(Debug, Clone)]
pub(crate) struct SealSplit {
    /// the open file's name, and its copy
    pub name: String,
    pub stored: Stored,
    /// sha256 of the items file as the task wrote it
    pub sha256: String,
    pub stem: String,
    pub items: Vec<Value>,
    pub open_items: Vec<Value>,
    pub seed: i64,
    pub hidden_share: f64,
    pub count: usize,
}

/// Everything an answer's files came to, before the lock is taken.
#[derive(Default)]
pub(crate) struct Stash {
    /// by name: the artifacts, and the files of the library blocks
    pub artifacts: HashMap<String, Copied>,
    /// by tool name
    pub tools: HashMap<String, Copied>,
    /// by the file the answer names under "seal"
    pub seals: HashMap<String, SealSplit>,
}

impl Engine {
    /// Hashes and copies the files an answer lists, and splits its sealed items. Runs without the engine lock: the copies
    /// are content-addressed, so an unused one is harmless.
    pub(crate) fn stash_answer(&self, order_id: &str, d: &TaskDef, answer: &Value, approach_dir: Option<&Path>)
        -> Result<Stash> {
        let mut stash = Stash::default();
        if default_page(d).is_some() {
            let seals = d.has_tool("seal-tests");
            if seals {
                // first: a list that cannot be sealed stops the post before any copy
                self.stash_seals(order_id, d, answer, approach_dir, &mut stash)?;
            }
            for name in artifact_names(d, answer) {
                if let Entry::Vacant(place) = stash.artifacts.entry(name) {
                    let copied = self.copy_in(order_id, &d.id, approach_dir, place.key())?;
                    place.insert(copied);
                }
            }
            if seals {
                self.refuse_sealed_copies(order_id, &mut stash)?;
            }
        }
        if d.writes_to("tools") {
            for t in list_of(answer, "tools") {
                let name = name_of(t, "name");
                if !d.has_tool(&name) && !self.may_add_tool(d, &name) {
                    continue;
                }
                let copied = self.copy_in(order_id, &format!("tools/{name}"), approach_dir, &name_of(t, "file"))?;
                stash.tools.insert(name, copied);
            }
        }
        Ok(stash)
    }

    /// Copies the file `name` under the approach folder into `folder` of the order. Missing when it is absent or outside.
    fn copy_in(&self, order_id: &str, folder: &str, approach_dir: Option<&Path>, name: &str) -> Result<Copied> {
        let Some(src) = inside(approach_dir, name) else {
            let crowded = folder_inside(approach_dir, name).is_some_and(|f| files_below(&f, name).len() > FOLDER_MAX);
            return Ok(if crowded { Copied::Crowded } else { Copied::Missing });
        };
        let (path, sha, bytes) = self.stash(order_id, folder, &src)?;
        Ok(Copied::File(Stored { path, sha, bytes }))
    }

    /// Splits every items file the answer hands over. Raises when there is none, when one cannot be sealed, or when the rest
    /// of the answer holds a hidden item: the tasks that count on the hidden items must not start without them.
    fn stash_seals(&self, order_id: &str, d: &TaskDef, answer: &Value, approach_dir: Option<&Path>, stash: &mut Stash)
        -> Result<()> {
        let mut hidden: IndexSet<String> = IndexSet::new();
        for seal in list_of(answer, "seal") {
            let file = field(seal, "file");
            let split = self.seal_items(order_id, d, &file, seal.get("hidden_share"), approach_dir)?;
            let open = texts_of(&split.open_items);
            hidden.extend(texts_of(&split.items).into_iter().filter(|t| !open.contains(t)));
            stash.artifacts.insert(split.name.clone(), Copied::File(split.stored.clone()));
            stash.seals.insert(file, split);
        }
        if stash.seals.is_empty() {
            return Err(Error::invalid("The answer seals no test items. List the file that holds them under \"seal\"."));
        }
        // The rest of the answer (summary, numbers, notes, journal, requests, tools) carries counts, never items.
        let rest: Map<String, Value> = answer.as_object().into_iter().flatten()
            .filter(|(k, _)| k.as_str() != "seal")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if holds_sealed(py::dumps(&Value::Object(rest)).as_bytes(), &hidden) {
            return Err(Error::invalid("The answer holds a sealed item outside the items file. \
                                       Post counts and seeds, never the items."));
        }
        Ok(())
    }

    /// Splits one items file with a secret draw (DESIGN 5.5 H). The seed of an earlier split is reused when it still gives
    /// the same hidden items, so a rerun moves nothing.
    pub(crate) fn seal_items(&self, order_id: &str, d: &TaskDef, file: &str, share_raw: Option<&Value>, approach_dir: Option<&Path>)
        -> Result<SealSplit> {
        let refuse = |why: String| Error::invalid(format!("The test items could not be sealed: {why}"));
        let Some(src) = inside(approach_dir, file) else {
            return Err(refuse(format!("{file} is missing or outside its folder.")));
        };
        if std::fs::metadata(&src)?.len() > SEAL_MAX_BYTES {
            return Err(refuse(format!("{file} is larger than 20 MB.")));
        }
        let not_json = || refuse(format!("{file} is not JSON."));
        let data = std::fs::read(&src).map_err(|_| not_json())?;
        // Python reads a UTF-8 byte order mark as part of the encoding, so it is skipped here
        let body = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&data);
        let parsed: Value = serde_json::from_slice(body).map_err(|_| not_json())?;
        let items = match parsed {
            Value::Array(items) if items.len() >= 2 => items,
            _ => return Err(refuse(format!("{file} must be a JSON list of at least 2 items."))),
        };
        if has_wide_integer(body) {
            return Err(refuse(format!("{file} holds a whole number of more than 64 bits. Write it as a text.")));
        }
        let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if !is_name(&stem) {
            return Err(refuse(format!("{file} has a name that is not allowed.")));
        }
        let share = share_of(share_raw);
        let prev = self.store.latest_with_hidden(order_id, "tests", &format!("{}/sealed/{stem}", d.id))?;
        let seed = prev.and_then(|p| reusable_seed(&p.value, &items, share))
            .unwrap_or_else(|| (self.draw)(1 << 31) as i64);
        let (open, hidden) = split(&items, seed, share);
        let open_name = format!("sealed-open-{stem}.json");
        let open_data = format!("{}\n", py::dumps_pretty(&Value::Array(open.clone()), false, true));
        let (path, sha, bytes) = self.stash_bytes(order_id, &d.id, &open_name, open_data.as_bytes())?;
        Ok(SealSplit {
            name: open_name,
            stored: Stored { path, sha, bytes },
            sha256: sha256_hex(&data),
            stem,
            items: hidden,
            open_items: open,
            seed,
            hidden_share: share,
            count: items.len(),
        })
    }

    /// Marks every stashed artifact that is the items file or holds a hidden item, and deletes its copy: nothing may carry
    /// one out.
    fn refuse_sealed_copies(&self, order_id: &str, stash: &mut Stash) -> Result<()> {
        let texts: IndexSet<String> = stash.seals.values().flat_map(|s| texts_of(&s.items)).collect();
        let whole: HashSet<String> = stash.seals.values().map(|s| s.sha256.clone()).collect();
        let own: HashSet<String> = stash.seals.values().map(|s| s.name.clone()).collect();
        // Decide for every stored path first: two artifacts may share one copy (the same content under two names).
        let mut marked: Vec<(String, PathBuf)> = Vec::new();
        for (name, copied) in stash.artifacts.iter() {
            let Copied::File(stored) = copied else { continue };
            if own.contains(name) {
                continue;
            }
            let path = self.runs_dir.join(order_id).join(&stored.path);
            if whole.contains(&stored.sha) || holds_sealed(&std::fs::read(&path)?, &texts) {
                marked.push((name.clone(), path));
            }
        }
        for (_, path) in &marked {
            remove_copy(path)?;
        }
        for (name, _) in marked {
            stash.artifacts.insert(name, Copied::Sealed);
        }
        Ok(())
    }
}

/// The answer with every listed folder replaced by the files in it. A maker that saves forty traces in outputs/traces lists
/// the folder, and the tasks after it need the files (PILOT-LOG.md, F12).
pub(crate) fn with_open_folders(answer: &Value, approach_dir: Option<&Path>) -> Value {
    let mut answer = answer.clone();
    let open = |list: Option<&mut Value>| {
        let Some(Value::Array(names)) = list else { return };
        let mut all: Vec<Value> = Vec::new();
        for name in std::mem::take(names) {
            let text = text_of(&name);
            let files = folder_inside(approach_dir, &text).map(|f| files_below(&f, &text)).unwrap_or_default();
            if files.is_empty() || files.len() > FOLDER_MAX {
                all.push(name);
            } else {
                all.extend(files.into_iter().map(Value::String));
            }
        }
        let mut seen = HashSet::new();
        all.retain(|n| seen.insert(text_of(n)));
        *names = all;
    };
    open(answer.get_mut("artifacts"));
    if let Some(Value::Array(blocks)) = answer.get_mut("library") {
        blocks.iter_mut().for_each(|b| open(b.get_mut("files")));
    }
    answer
}

/// The names of the files in a folder and below it, in order, each starting with the folder's own name. Links, hidden files
/// and Python's leftovers do not count. It stops a little above FOLDER_MAX.
fn files_below(folder: &Path, name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut left = vec![(folder.to_path_buf(), name.trim_end_matches('/').to_string())];
    while let Some((dir, name)) = left.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let (Ok(kind), Ok(base)) = (entry.file_type(), entry.file_name().into_string()) else { continue };
            if base.starts_with('.') || base == "__pycache__" {
                continue;
            }
            let name = format!("{name}/{base}");
            if kind.is_dir() {
                left.push((entry.path(), name));
            } else if kind.is_file() {
                found.push(name);
            }
        }
        if found.len() > FOLDER_MAX {
            break;
        }
    }
    found.sort();
    found
}

/// The names an answer's files go by: its artifacts, and the files of its library blocks when the task writes the library.
fn artifact_names(d: &TaskDef, answer: &Value) -> Vec<String> {
    let mut names: Vec<String> = list_of(answer, "artifacts").iter().map(text_of).collect();
    if d.writes_to("library") {
        for block in list_of(answer, "library") {
            names.extend(list_of(block, "files").iter().map(text_of));
        }
    }
    names
}

/// Every text an item list shows: each long string in each item (DESIGN 5.5 H).
fn texts_of(items: &[Value]) -> IndexSet<String> {
    items.iter().flat_map(sealed_texts).collect()
}

/// The same draw as tools/builtin/seal_tests.py, with at least one item on each side: (open, hidden).
pub(crate) fn split(items: &[Value], seed: i64, share: f64) -> (Vec<Value>, Vec<Value>) {
    let n = items.len();
    let n_hidden = ((share * n as f64 + 0.5).floor().max(1.0) as usize).min(n.saturating_sub(1));
    let mut order: Vec<usize> = (0..n).collect();
    Random::from_int(seed.unsigned_abs()).shuffle(&mut order);
    let hidden_idx: HashSet<usize> = order[..n_hidden].iter().copied().collect();
    let (mut open, mut hidden) = (Vec::new(), Vec::new());
    for (i, item) in items.iter().enumerate() {
        if hidden_idx.contains(&i) {
            hidden.push(item.clone());
        } else {
            open.push(item.clone());
        }
    }
    (open, hidden)
}

/// The seed of an earlier split of the same items, when it still gives the same hidden items and the same share.
fn reusable_seed(prev: &Value, items: &[Value], share: f64) -> Option<i64> {
    let seed = prev.get("seed")?.as_i64()?;
    let stored = prev.get("items")?;
    let count_ok = prev.get("count").is_some_and(|c| same(c, &json!(items.len())));
    let share_ok = prev.get("hidden_share").and_then(Value::as_f64) == Some(share);
    let (_, hidden) = split(items, seed, share);
    (count_ok && share_ok && same(&Value::Array(hidden), stored)).then_some(seed)
}

/// `float(raw)` as Python takes it, or the default 0.5. Clamped to 0.1 to 0.9.
fn share_of(raw: Option<&Value>) -> f64 {
    let share = raw.filter(|v| !v.is_null()).and_then(float_of).unwrap_or(0.5);
    if share.is_finite() { share.clamp(0.1, 0.9) } else { 0.5 }
}

fn float_of(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float(s),
        _ => None,
    }
}

/// Python's `float(text)` for text: white space around it, and single underscores between digits (`1_0` is 10).
fn py_float(text: &str) -> Option<f64> {
    let chars: Vec<char> = py::strip(text).chars().collect();
    let digit = |c: Option<&char>| c.is_some_and(char::is_ascii_digit);
    let mut plain = String::new();
    for (i, ch) in chars.iter().enumerate() {
        if *ch != '_' {
            plain.push(*ch);
        } else if !(digit(i.checked_sub(1).and_then(|j| chars.get(j))) && digit(chars.get(i + 1))) {
            return None;
        }
    }
    plain.parse().ok()
}

/// True when the JSON text holds a whole number that fits neither i64 nor u64: serde_json would make it a float, and the
/// items would change without a word. Strings are skipped (escapes included); the text is valid JSON already.
fn has_wide_integer(text: &[u8]) -> bool {
    let (mut in_string, mut escaped, mut i) = (false, false, 0);
    while i < text.len() {
        let b = text[i];
        i += 1;
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
        } else if b == b'"' {
            in_string = true;
        } else if b.is_ascii_digit() || b == b'-' {
            let start = i - 1;
            while i < text.len() && matches!(text[i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                i += 1;
            }
            let token = &text[start..i];
            let whole = !token.iter().any(|c| matches!(c, b'.' | b'e' | b'E'));
            let fits = std::str::from_utf8(token).is_ok_and(|t| t.parse::<i64>().is_ok() || t.parse::<u64>().is_ok());
            if whole && !fits {
                return true;
            }
        }
    }
    false
}

/// Python's `re.fullmatch(NAME_RE, text)`: the `$` of NAME_RE must not match before a last newline.
fn is_name(text: &str) -> bool {
    NAME_RE.is_match(text) && !text.ends_with('\n')
}

/// Deletes a copy. A copy that is already gone is fine (Python's unlink(missing_ok=True)).
fn remove_copy(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
