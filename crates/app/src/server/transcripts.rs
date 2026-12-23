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
/// A line longer than this is cut: its first bytes are kept.
const LINE_LIMIT: usize = 5 << 20;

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
        let lines = Backward::open(&folder.join("transcript.jsonl"))?;
        jsonl_text(lines, tail)?
    } else {
        let lines = Backward::open(&folder.join("transcript.txt"))?;
        plain_text(lines, tail)?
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
pub(crate) fn plain_text(lines: Backward, tail: usize) -> Reply<String> {
    let mut picked = Vec::new();
    for line in lines {
        if picked.len() >= tail {
            break;
        }
        picked.push(String::from_utf8_lossy(&line?).into_owned());
    }
    picked.reverse();
    Ok(with_final_break(&picked.join("\n")))
}

/// The last `tail` rendered lines of a stream-json transcript, joined.
pub(crate) fn jsonl_text(lines: Backward, tail: usize) -> Reply<String> {
    let mut newest_first: Vec<String> = Vec::new();
    for line in lines {
        if newest_first.len() >= tail {
            break;
        }
        let text = String::from_utf8_lossy(&line?).into_owned();
        let mut items = render_line(py_strip(&text))?;
        items.reverse();
        newest_first.extend(items);
    }
    newest_first.truncate(tail);
    newest_first.reverse();
    Ok(with_final_break(&newest_first.join("\n")))
}

fn with_final_break(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("{text}\n") }
}

/// A transcript line that the reader cannot render: Python would have failed on it (500).
#[derive(Debug)]
pub(crate) struct Crash;

impl From<Crash> for Refusal {
    fn from(_: Crash) -> Refusal {
        Refusal::new(500, "Internal Server Error")
    }
}

/// What `_render_jsonl` makes of one line of stream-json (already stripped). Lines that are not JSON stay as they are.
fn render_line(raw: &str) -> Result<Vec<String>, Crash> {
    let Ok(event) = py::loads(raw) else { return Ok(vec![raw.to_string()]) };
    let Value::Object(event) = event else { return Err(Crash) };
    let message = event.get("message").filter(|m| py::truthy(m));
    let content = match message {
        None => None,
        Some(Value::Object(message)) => message.get("content"),
        Some(_) => return Err(Crash),
    };
    let blocks: &[Value] = match content {
        Some(Value::Array(blocks)) => blocks,
        _ => &[],
    };
    let mut out = Vec::new();
    match event.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            for block in blocks {
                let block = block.as_object().ok_or(Crash)?;
                match block.get("type").and_then(Value::as_str) {
                    Some("text") if block.get("text").is_some_and(py::truthy) => match block.get("text") {
                        Some(Value::String(text)) => out.push(text.clone()),
                        _ => return Err(Crash),
                    },
                    Some("tool_use") => {
                        let name = py::str_of(block.get("name").unwrap_or(&Value::Null));
                        out.push(format!("tool: {name} {}", short(block.get("input").unwrap_or(&Value::Null), 200)));
                    }
                    _ => {}
                }
            }
        }
        Some("user") => {
            for block in blocks {
                let block = block.as_object().ok_or(Crash)?;
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let content = block.get("content").cloned().unwrap_or_else(|| json!(""));
                    out.push(format!("result: {}", short(&content, 200)));
                }
            }
        }
        Some("result") => {
            let state = if event.get("is_error").is_some_and(py::truthy) { "error" } else { "done" };
            let result = event.get("result").cloned().unwrap_or_else(|| json!(""));
            out.push(format!("result ({state}): {}", short(&result, 1000)));
        }
        _ => {}
    }
    Ok(out)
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

/// Python's `str.strip()`: whitespace, and the separators \x1c to \x1f as well.
fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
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

fn is_continuation(byte: u8) -> bool {
    (0x80..=0xbf).contains(&byte)
}

/// The lines of a file, the last one first. It reads from the end in blocks, at most READ_LIMIT bytes in all, and it never
/// holds more than LINE_LIMIT bytes of one line.
pub(crate) struct Backward {
    file: File,
    /// the bytes before this offset are not read yet
    offset: u64,
    read: u64,
    block: u64,
    limit: u64,
    /// the bytes of the line being read that come after `offset`: its start is not read yet
    tail: Vec<u8>,
    /// complete lines, the one nearest the end first
    ready: VecDeque<Vec<u8>>,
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
            ready: VecDeque::new(),
            at_end: true,
            ended: size == 0,
        })
    }

    fn emit(&mut self, mut line: Vec<u8>) {
        let was_end = std::mem::replace(&mut self.at_end, false);
        if was_end && line.is_empty() {
            return;
        }
        line.truncate(LINE_LIMIT);
        self.ready.push_back(line);
    }

    /// Reads the block before `offset`. It starts where no break or character is cut, then takes the lines it completes.
    fn fill(&mut self) -> io::Result<()> {
        let mut start = self.offset.saturating_sub(self.block);
        let mut block = self.read_span(start, self.offset)?;
        loop {
            let cut = matches!(block.first(), Some(&b) if is_continuation(b) || b == b'\n');
            if start == 0 || !cut {
                break;
            }
            start -= 1;
            let mut before = self.read_span(start, start + 1)?;
            before.append(&mut block);
            block = before;
        }
        self.read += self.offset - start;
        self.offset = start;

        let found = breaks(&block);
        if found.is_empty() {
            block.append(&mut self.tail);
            block.truncate(LINE_LIMIT);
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
        let mut last = block[last_from..last_to].to_vec();
        last.append(&mut self.tail);
        self.emit(last);
        for &(from, to) in segments[1..segments.len() - 1].iter().rev() {
            self.emit(block[from..to].to_vec());
        }
        let (first_from, first_to) = segments[0];
        self.tail = block[first_from..first_to].to_vec();
        self.tail.truncate(LINE_LIMIT);
        Ok(())
    }

    fn read_span(&mut self, from: u64, to: u64) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0u8; (to - from) as usize];
        self.file.seek(SeekFrom::Start(from))?;
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

impl Iterator for Backward {
    type Item = io::Result<Vec<u8>>;

    fn next(&mut self) -> Option<io::Result<Vec<u8>>> {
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
                self.emit(first);
                continue;
            }
            if self.read >= self.limit {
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

/// What the `render` of every line gives, as a whole file read at once would give it (for the tests).
#[cfg(test)]
pub(crate) fn render_all(lines: &[&str]) -> Result<Vec<String>, Crash> {
    let mut out = Vec::new();
    for raw in lines {
        out.extend(render_line(py_strip(raw))?);
    }
    Ok(out)
}
