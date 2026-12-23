//! The transcript of one try: the last lines of what an agent wrote, read from the end of the file. A transcript can be hundreds of
//! megabytes, so no file is ever read whole (DESIGN.md §8.2).

use super::tasks::int_param;
use super::{App, Refusal, Reply, work};
use axum::extract::{Path, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use factory_core::{py, util};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

const TAIL_DEFAULT: i64 = 200;
const TAIL_MAX: i64 = 100_000;
const CHECKER_TRANSCRIPT: &str = "Checker transcripts are not shown: they hold the sealed test.";
/// The most bytes read from the end of one transcript.
const READ_LIMIT: u64 = 64 << 20;
/// The bytes read at a time.
const BLOCK: u64 = 256 << 10;
/// The first bytes of a line that are kept. A longer line keeps these and its whole length.
const LINE_KEEP: usize = 16 << 20;
/// A stream-json line up to this long is parsed whole; a longer one is shown cut.
const JSON_LINE: u64 = 16 << 20;
/// A text line up to this long is shown whole; a longer one is shown cut.
const TEXT_LINE: u64 = 1 << 20;
/// How many characters of a cut line are shown.
const CUT_CHARS: usize = 2000;
/// The most text one answer holds: older lines are left out when it is full.
const OUTPUT_LIMIT: usize = 32 << 20;
const LEFT_OUT: &str = "(older lines are left out)";

/// GET /api/orders/{oid}/attempts/{aid}/transcript?tail=n: the last lines of a try, as plain readable lines.
pub async fn transcript(
    State(app): State<Arc<App>>,
    Path((oid, aid)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<Response> {
    let aid: i64 = aid.trim().parse().map_err(|_| Refusal::new(422, "The try must be a whole number."))?;
    let tail = int_param(&query, "tail", TAIL_DEFAULT)?.clamp(1, TAIL_MAX) as usize;
    work(app, move |app| transcript_answer(app, &oid, aid, tail)).await
}

fn transcript_answer(app: &App, oid: &str, aid: i64, tail: usize) -> Reply<Response> {
    app.need_order(oid)?;
    let attempt = app
        .factory
        .store
        .get_attempt(aid)?
        .filter(|a| a.order_id == oid)
        .ok_or_else(|| Refusal::new(404, format!("There is no try {aid} in order {oid}.")))?;
    if attempt.role == "checker" {
        return Err(Refusal::new(403, CHECKER_TRANSCRIPT));
    }
    let folder = attempt_folder(&attempt.workdir, &app.factory.runs_dir, oid)
        .ok_or_else(|| Refusal::new(404, "There is no transcript for this try yet."))?;
    let text = if folder.join("transcript.jsonl").is_file() {
        let mut lines = Backward::open(&folder.join("transcript.jsonl"))?;
        jsonl_text(&mut lines, tail)?
    } else {
        let mut lines = Backward::open(&folder.join("transcript.txt"))?;
        plain_text(&mut lines, tail)?
    };
    Ok(([(CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response())
}

/// The attempt's folder. Stored paths may be absolute or relative to the repo root or the runs folder.
fn attempt_folder(workdir: &str, runs: &FsPath, oid: &str) -> Option<PathBuf> {
    let p = FsPath::new(workdir);
    let candidates: Vec<PathBuf> = if p.is_absolute() {
        vec![p.to_path_buf()]
    } else {
        let parent = runs.parent().map(|d| d.join(p));
        [Some(util::repo_root().join(p)), parent, Some(runs.join(oid).join(p))].into_iter().flatten().collect()
    };
    candidates.into_iter().find(|c| c.join("transcript.jsonl").is_file() || c.join("transcript.txt").is_file())
}

/// The last `tail` lines of a text transcript, joined.
pub(crate) fn plain_text(lines: &mut Backward, tail: usize) -> Reply<String> {
    let shown = |line: &Line| vec![shown_text(line, TEXT_LINE)];
    last_shown(lines, tail, &shown)
}

/// The last `tail` rendered lines of a stream-json transcript, joined.
pub(crate) fn jsonl_text(lines: &mut Backward, tail: usize) -> Reply<String> {
    let shown = |line: &Line| if line.len > JSON_LINE { vec![cut(line)] } else { render_line(py::strip(&lossy(&line.head))) };
    last_shown(lines, tail, &shown)
}

/// The newest `tail` shown lines, oldest first. When the reading limit or the output limit stopped the search before enough
/// lines were found, the answer starts with a line that says so.
fn last_shown(lines: &mut Backward, tail: usize, shown: &dyn Fn(&Line) -> Vec<String>) -> Reply<String> {
    let mut newest_first: Vec<String> = Vec::new();
    let mut size = 0;
    let mut left_out = false;
    loop {
        if newest_first.len() >= tail {
            break;
        }
        if size >= OUTPUT_LIMIT {
            left_out = true;
            break;
        }
        let Some(line) = lines.next() else {
            left_out = lines.cut;
            break;
        };
        let items = shown(&line?);
        size += items.iter().map(String::len).sum::<usize>();
        newest_first.extend(items.into_iter().rev());
    }
    newest_first.truncate(tail);
    newest_first.reverse();
    if left_out {
        newest_first.insert(0, LEFT_OUT.to_string());
    }
    Ok(with_final_break(&newest_first.join("\n")))
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A line too long to show whole: its first characters, and how many megabytes it is.
fn cut(line: &Line) -> String {
    let head = &line.head[..line.head.len().min(CUT_CHARS * 4)];
    let mb = line.len.div_ceil(1 << 20);
    format!("{} … (a line of {mb} MB)", py::head(&lossy(head), CUT_CHARS))
}

/// A text line as it is shown: whole when it is short enough, else cut.
fn shown_text(line: &Line, whole_up_to: u64) -> String {
    if line.len > whole_up_to { cut(line) } else { lossy(&line.head) }
}

fn with_final_break(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("{text}\n") }
}

/// One line of Claude Code's stream-json as plain readable lines. What is no JSON object stays as it is, and a part that has
/// another shape than expected is left out.
fn render_line(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let Ok(Value::Object(event)) = py::loads(raw) else { return vec![raw.to_string()] };
    let get = |key: &str| event.get(key).unwrap_or(&Value::Null);
    let blocks = get("message")["content"].as_array().into_iter().flatten();
    match get("type").as_str() {
        Some("assistant") => blocks
            .filter_map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().filter(|text| !text.is_empty()).map(str::to_string),
                Some("tool_use") => Some(format!("tool: {} {}", py::str_of(&block["name"]), short(&block["input"], 200))),
                _ => None,
            })
            .collect(),
        Some("user") => blocks
            .filter(|block| block["type"].as_str() == Some("tool_result"))
            .map(|block| format!("result: {}", short(block.get("content").unwrap_or(&json!("")), 200)))
            .collect(),
        Some("result") => {
            let state = if py::truthy(get("is_error")) { "error" } else { "done" };
            vec![format!("result ({state}): {}", short(event.get("result").unwrap_or(&json!("")), 1000))]
        }
        _ => Vec::new(),
    }
}

/// `short` of the transcript: text as it is, anything else as JSON, cut to `limit` characters with an ellipsis.
fn short(value: &Value, limit: usize) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => py::dumps_text(other),
    };
    if text.chars().count() <= limit {
        text
    } else {
        format!("{}…", py::head(&text, limit - 1))
    }
}

/// The line breaks of `text` as Python's `str.splitlines` sees them, as (start, length) in bytes. A break is never cut by the
/// caller's blocks (see `Backward::fill`).
fn breaks(text: &[u8]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        match break_at(&text[at..]) {
            Some(len) => {
                found.push((at, len));
                at += len;
            }
            None => at += 1,
        }
    }
    found
}

fn break_at(rest: &[u8]) -> Option<usize> {
    match rest {
        [b'\r', b'\n', ..] => Some(2),
        [b'\n' | b'\r' | 0x0b | 0x0c | 0x1c | 0x1d | 0x1e, ..] => Some(1),
        [0xc2, 0x85, ..] => Some(2),
        [0xe2, 0x80, 0xa8 | 0xa9, ..] => Some(3),
        _ => None,
    }
}

/// True when a line break starts before `at` and runs past it, so a block that starts at `at` would split it. `bytes` holds
/// the bytes around `at`.
fn straddles(bytes: &[u8], at: usize) -> bool {
    (1..=2).any(|back| at >= back && break_at(&bytes[at - back..]).is_some_and(|len| len > back))
}

/// A line of a transcript: its first bytes (at most LINE_KEEP) and its whole length.
pub(crate) struct Line {
    pub(crate) head: Vec<u8>,
    pub(crate) len: u64,
}

/// The lines of a file, the last one first. It reads from the end in blocks, at most READ_LIMIT bytes in all, and it never
/// holds more than LINE_KEEP bytes of one line.
pub(crate) struct Backward {
    file: File,
    /// the bytes before this offset are not read yet
    offset: u64,
    read: u64,
    block: u64,
    limit: u64,
    /// the first bytes of the line being read that come after `offset`, and its length
    tail: Vec<u8>,
    tail_len: u64,
    /// complete lines, the one nearest the end first
    ready: VecDeque<Line>,
    /// the reading stopped at the limit before the start of the file
    pub(crate) cut: bool,
    /// the segment after the file's last break has not been seen: an empty one is no line
    at_end: bool,
    /// the start of the file has been reached and its line handed out
    ended: bool,
}

impl Backward {
    pub(crate) fn open(path: &FsPath) -> io::Result<Backward> {
        Backward::with(path, BLOCK, READ_LIMIT)
    }

    /// As `open`, with the block size and the read limit given (the tests use small ones).
    pub(crate) fn with(path: &FsPath, block: u64, limit: u64) -> io::Result<Backward> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Backward {
            file,
            offset: size,
            read: 0,
            block,
            limit,
            tail: Vec::new(),
            tail_len: 0,
            ready: VecDeque::new(),
            cut: false,
            at_end: true,
            ended: size == 0,
        })
    }

    fn emit(&mut self, mut head: Vec<u8>, len: u64) {
        let was_end = std::mem::replace(&mut self.at_end, false);
        if was_end && len == 0 {
            return;
        }
        head.truncate(LINE_KEEP);
        self.ready.push_back(Line { head, len });
    }

    /// Reads the block before `offset`. It starts at a safe cut (see `next_block`), then takes the lines it completes.
    fn fill(&mut self) -> io::Result<()> {
        let (start, mut block) = self.next_block()?;
        self.read += self.offset - start;
        self.offset = start;

        let found = breaks(&block);
        if found.is_empty() {
            self.tail_len += block.len() as u64;
            block.append(&mut self.tail);
            block.truncate(LINE_KEEP);
            self.tail = block;
            return Ok(());
        }
        let mut segments = Vec::with_capacity(found.len() + 1);
        let mut from = 0;
        for (at, len) in found {
            segments.push((from, at));
            from = at + len;
        }
        segments.push((from, block.len()));
        let (last_from, last_to) = segments[segments.len() - 1];
        let last_len = (last_to - last_from) as u64 + std::mem::take(&mut self.tail_len);
        let mut last = block[last_from..last_to].to_vec();
        last.append(&mut self.tail);
        self.emit(last, last_len);
        for &(from, to) in segments[1..segments.len() - 1].iter().rev() {
            self.emit(block[from..to].to_vec(), (to - from) as u64);
        }
        let (first_from, first_to) = segments[0];
        self.tail = block[first_from..first_to].to_vec();
        self.tail.truncate(LINE_KEEP);
        self.tail_len = (first_to - first_from) as u64;
        Ok(())
    }

    /// The bytes from the last safe cut before `offset` to `offset`, and where they start. A cut is safe when no line break
    /// starts before it and runs past it (`straddles`). The bytes are read in one block of `self.block` bytes; when none of
    /// them is a safe cut, the block is made bigger. The bytes before the cut are read again by the next call, so the reading
    /// costs about as much as the bytes it takes.
    fn next_block(&mut self) -> io::Result<(u64, Vec<u8>)> {
        let mut size = self.block.max(3);
        loop {
            let from = self.offset.saturating_sub(size);
            // two bytes before `from` are read too: a break that starts there may run into the block
            let look = from.saturating_sub(2);
            let mut bytes = self.read_span(look, self.offset)?;
            let cut = (from..self.offset).find(|&at| !straddles(&bytes, (at - look) as usize));
            if let Some(at) = cut {
                bytes.drain(..(at - look) as usize);
                return Ok((at, bytes));
            }
            size = size.saturating_mul(2);
        }
    }

    fn read_span(&mut self, from: u64, to: u64) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0u8; (to - from) as usize];
        self.file.seek(SeekFrom::Start(from))?;
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

impl Iterator for Backward {
    type Item = io::Result<Line>;

    fn next(&mut self) -> Option<io::Result<Line>> {
        loop {
            if let Some(line) = self.ready.pop_front() {
                return Some(Ok(line));
            }
            if self.offset == 0 {
                if self.ended {
                    return None;
                }
                self.ended = true;
                let first = std::mem::take(&mut self.tail);
                let len = std::mem::take(&mut self.tail_len);
                self.emit(first, len);
                continue;
            }
            if self.read >= self.limit {
                self.cut = true;
                return None;
            }
            if let Err(e) = self.fill() {
                self.ended = true;
                return Some(Err(e));
            }
        }
    }
}

/// Python's `str.splitlines()` of a text, for checking the reader against it.
#[cfg(test)]
pub(crate) fn py_splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut from = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next_len = match c {
            '\r' if matches!(chars.peek(), Some((_, '\n'))) => {
                chars.next();
                2
            }
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}' => c.len_utf8(),
            _ => continue,
        };
        lines.push(&text[from..at]);
        from = at + next_len;
    }
    if from < text.len() {
        lines.push(&text[from..]);
    }
    lines
}

/// What a whole file read at once gives (for the tests).
#[cfg(test)]
pub(crate) fn render_all(lines: &[&str]) -> Vec<String> {
    lines.iter().flat_map(|raw| render_line(py::strip(raw))).collect()
}

#[cfg(test)]
#[path = "transcripts_tests.rs"]
mod tests;
