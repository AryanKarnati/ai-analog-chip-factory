//! Tests of the tasks, pages, signatures, the foundry, the council, the loops and the transcripts (tests/test_server.py).

use super::super::testkit::{Site, site, site_with};
use super::super::transcripts::{Backward, jsonl_text, plain_text, py_splitlines, render_all};
use factory_agents::machine::Machine;
use factory_core::contracts::{Attempt, Settings, Status};
use factory_core::store::Put;
use factory_engine::Engine;
use serde_json::{Value, json};

// ───────────────────────── drivers: what the engine's test kit does, for the server's tests ─────────────────────────

/// A maker's answer: one number on the first page the task may write.
fn maker_answer(eng: &Engine, oid: &str, tid: &str) -> Value {
    let d = eng.task_def(oid, tid).unwrap();
    let page = if d.writes_to("orders") { "orders".to_string() } else { d.writes[0].clone() };
    json!({"summary": format!("{tid} made"), "numbers": [{"name": "x", "value": 1, "page": page}],
           "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [], "decision_needed": null})
}

/// Posts a maker's answer for a task. A task that seals test items hands over two short ones.
fn post_task(eng: &Engine, oid: &str, tid: &str) {
    let mut ans = maker_answer(eng, oid, tid);
    let maker = eng.runs_dir.join("fake-maker");
    let mut dir = None;
    if eng.task_def(oid, tid).unwrap().has_tool("seal-tests") {
        std::fs::create_dir_all(&maker).unwrap();
        std::fs::write(maker.join("items.json"), r#"["one", "two"]"#).unwrap();
        ans["seal"] = json!([{"file": "items.json"}]);
        dir = Some(maker.as_path());
    }
    let used = eng.state(oid, tid).unwrap().claim_inputs;
    eng.post(oid, tid, "loop-01", None, &ans, &used, dir, false).unwrap();
}

/// Claims and posts until nothing is ready. Tasks in `hold` are claimed and left on their lease.
fn work(eng: &Engine, oid: &str, hold: &[&str]) {
    for _ in 0..500 {
        let Some(tid) = eng.claim(oid, "loop-01").unwrap() else { return };
        if !hold.contains(&tid.as_str()) {
            post_task(eng, oid, &tid);
        }
    }
    panic!("work did not settle");
}

/// Works, and signs the person tasks named in `sign`, until nothing moves.
fn drive_until(eng: &Engine, oid: &str, sign: &[&str], hold: &[&str]) {
    for _ in 0..200 {
        work(eng, oid, hold);
        let snap = eng.snapshot(oid, 0).unwrap();
        let todo: Vec<String> = snap["waiting"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["kind"] == "sign" && sign.contains(&w["task"].as_str().unwrap()))
            .map(|w| w["task"].as_str().unwrap().to_string())
            .collect();
        if todo.is_empty() {
            return;
        }
        for tid in todo {
            eng.sign(oid, &tid, "tester", "", None, None).unwrap();
        }
    }
    panic!("drive did not settle");
}

/// An order whose person task `task` waits for its signature (every other task is done).
fn waiting_for_signature(s: &Site, task: &str) -> String {
    let oid = s.order();
    work(s.eng(), &oid, &[]);
    assert_eq!(s.eng().state(&oid, task).unwrap().status, Status::Person);
    oid
}

/// An order whose foundry task waits at the foundry, with the person tasks signed.
fn at_the_foundry(s: &Site) -> String {
    let oid = s.order();
    let eng = s.eng();
    drive_until(eng, &oid, &["sign-access", "sign-tapeout"], &["foundry-accept"]);
    eng.foundry_wait(&oid, "foundry-accept", "loop-01").unwrap();
    assert_eq!(eng.state(&oid, "foundry-accept").unwrap().lease.as_deref(), Some("foundry"));
    oid
}

// ───────────────────────── tasks and their details ─────────────────────────

#[test]
fn test_task_detail() {
    let s = site();
    let oid = s.order();
    let d = s.get(&format!("/api/orders/{oid}/tasks/trace-ops")).json();
    assert_eq!(d["def"]["id"], "trace-ops");
    assert_eq!(d["state"]["status"], "ready");
    assert_eq!(d["attempts"], json!([]));
    assert_eq!(d["entries"], json!([]));
    assert_eq!(d["tests"], json!([]));
    assert_eq!(d["journal"], json!([]));
    assert_eq!(d["council"], json!([]));
    assert_eq!(d["inputs"], json!({}));
}

#[test]
fn test_unknown_order_and_task_are_404_with_sentences() {
    let s = site();
    let oid = s.order();
    let r = s.get("/api/orders/order-99");
    assert!(r.status == 404 && r.detail().contains("order-99"));
    let r = s.get(&format!("/api/orders/{oid}/tasks/not-a-task"));
    assert!(r.status == 404 && r.detail().contains("not-a-task"));
    let r = s.get(&format!("/api/orders/{oid}/pages/nowhere"));
    assert_eq!(r.status, 404);
}

#[test]
fn test_pages() {
    let s = site();
    let oid = s.order();
    let tools = s.get(&format!("/api/orders/{oid}/pages/tools")).json();
    assert_eq!(tools.as_array().unwrap().len(), 40);
    let reqs = s.get(&format!("/api/orders/{oid}/pages/requests")).json();
    let keys: Vec<&str> = reqs.as_array().unwrap().iter().map(|e| e["key"].as_str().unwrap()).collect();
    assert!(!keys.is_empty() && keys.iter().all(|k| k.starts_with("Q-")));
    let run = s.get(&format!("/api/orders/{oid}/pages/tools?prefix=run-")).json();
    assert!(!run.as_array().unwrap().is_empty());
    let history = s.get(&format!("/api/orders/{oid}/pages/requests/history?key=Q-01")).json();
    assert_eq!(history[0]["version"], 1);
}

#[test]
fn test_hidden_entries_are_never_returned_on_pages() {
    let s = site();
    let oid = s.order();
    let store = s.store();
    let hidden = Put { author: "checker", hidden: true, ..Put::default() };
    store.put_entry(&oid, "tests", "trace-ops/hidden", &json!({"secret": 4242}), hidden).unwrap();
    store.put_entry(&oid, "tests", "trace-ops/open", &json!({"description": "open part"}), Put::by("checker")).unwrap();

    let pages = s.get(&format!("/api/orders/{oid}/pages/tests")).text();
    assert!(!pages.contains("4242") && !pages.contains("secret"));
    assert!(pages.contains("trace-ops/open"));
    assert!(!pages.contains("trace-ops/hidden"));

    let hist = s.get(&format!("/api/orders/{oid}/pages/tests/history?key=trace-ops/hidden"));
    assert!(hist.status == 200 && !hist.text().contains("4242") && hist.json() == json!([]));

    let detail = s.get(&format!("/api/orders/{oid}/tasks/trace-ops"));
    assert!(!detail.text().contains("4242") && !detail.text().contains("secret"));
    let sealed: Vec<Value> =
        detail.json()["tests"].as_array().unwrap().iter().filter(|e| e["key"] == "trace-ops/hidden").cloned().collect();
    assert!(!sealed.is_empty() && sealed[0]["value"] == json!({"sealed": true}));
}

// ───────────────────────── signatures ─────────────────────────

#[test]
fn test_redo_needs_a_result_and_a_reason() {
    let s = site();
    let oid = s.order();
    let r = s.post(&format!("/api/orders/{oid}/redo/trace-ops"), json!({"reason": "too rough"}));
    assert_eq!(r.status, 409);
    assert!(r.detail().contains("has no result yet"));
    let r = s.post(&format!("/api/orders/{oid}/redo/trace-ops"), json!({}));
    assert!(r.status == 409 && r.detail().contains("Say why"));
    assert_eq!(s.post(&format!("/api/orders/{oid}/redo/no-such-task"), json!({"reason": "x"})).status, 404);
}

#[test]
fn test_sign_refused_with_a_sentence() {
    let s = site();
    let oid = s.order();
    let r = s.post(&format!("/api/orders/{oid}/sign/trace-ops"), json!({"signer": "Ana"}));
    assert_eq!(r.status, 409);
    assert!(r.detail().contains("not a person task"));

    let r = s.post(&format!("/api/orders/{oid}/sign/sign-tapeout"), json!({"signer": "Ana"}));
    assert_eq!(r.status, 409);
    assert!(r.detail().contains("not waiting for a signature"));

    assert_eq!(s.post(&format!("/api/orders/{oid}/sign/no-such-task"), json!({})).status, 404);
}

#[test]
fn test_sign_needs_a_name() {
    let s = site();
    let oid = s.order();
    let r = s.post(&format!("/api/orders/{oid}/sign/sign-tapeout"), json!({"signer": "   "}));
    assert!(r.status == 422 && r.detail() == "Type your name to sign.");
    let r = s.post(&format!("/api/orders/{oid}/sign/sign-tapeout"), json!({}));
    assert!(r.status == 422 && r.detail() == "Type your name to sign.");
    assert_eq!(s.post(&format!("/api/orders/{oid}/sign/no-such-task"), json!({})).status, 404);
}

#[test]
fn test_sign_passes_covers_on_and_says_when_a_need_moved() {
    let s = site();
    let oid = waiting_for_signature(&s, "sign-access");
    let url = format!("/api/orders/{oid}/sign/sign-access");
    let need = s.eng().covers(&oid, "sign-access").unwrap()[0].clone();
    let version = need["version"].as_i64().unwrap();
    let name = need["task"].as_str().unwrap().to_string();

    let moved = s.post(&url, json!({"signer": "Ana", "covers": {name.clone(): version + 1}}));
    assert_eq!(moved.status, 409);
    assert_eq!(
        moved.detail(),
        format!("{name} was posted again while you were reading. Look at what changed, then sign.")
    );

    let r = s.post(&url, json!({"signer": "Ana", "covers": {name.clone(): version}}));
    assert_eq!(r.json(), json!({"ok": true, "task": "sign-access"}));

    let other = waiting_for_signature(&s, "sign-access");
    let r = s.post(&format!("/api/orders/{other}/sign/sign-access"), json!({"signer": "Ana"}));
    assert_eq!(r.json(), json!({"ok": true, "task": "sign-access"}));
}

#[test]
fn test_sign_covers_must_be_whole_versions() {
    let s = site();
    let oid = s.order();
    let url = format!("/api/orders/{oid}/sign/sign-access");
    for covers in [json!("survey-prior"), json!([1]), json!({"survey-prior": "1"}), json!({"survey-prior": 1.5}),
                   json!({"survey-prior": true}), json!({"survey-prior": -1}), json!({"survey-prior": null})] {
        let r = s.post(&url, json!({"signer": "Ana", "covers": covers.clone()}));
        assert_eq!(r.status, 422, "{covers}");
        assert_eq!(r.detail(), "Covers must be an object that maps each task to a whole version number.");
        let r = s.post(&url, json!({"signer": "Ana", "decisions": covers}));
        assert_eq!(r.status, 422);
    }
}

// ───────────────────────── the foundry ─────────────────────────

#[test]
fn test_foundry_with_nothing_waiting() {
    let s = site();
    let oid = s.order();
    let r = s.post(&format!("/api/orders/{oid}/foundry"), json!({"accepted": true, "report": "ok"}));
    assert_eq!(r.status, 409);
    assert_eq!(r.json()["detail"], "Nothing is waiting for the foundry.");
}

#[test]
fn test_foundry_answer_carries_checksums_and_none_shown_to_the_engine() {
    let s = site();
    let oid = at_the_foundry(&s);
    let body = json!({"accepted": true, "report": "Accepted.", "checksums": "ab12\ncd34", "none_shown": false});
    let r = s.post(&format!("/api/orders/{oid}/foundry"), body);
    assert_eq!(r.json(), json!({"ok": true, "task": "foundry-accept"}));
    let accepted = s.store().latest(&oid, "orders", "foundry-accept/accepted").unwrap().unwrap();
    assert_eq!(accepted.value["report"], "Accepted.");
}

#[test]
fn test_foundry_answer_with_a_bad_checksum_or_flag_is_422() {
    let s = site();
    let oid = s.order();
    for body in [json!({"accepted": true, "checksums": 5}), json!({"accepted": true, "none_shown": "yes"}),
                 json!({"accepted": "yes"})] {
        let r = s.post(&format!("/api/orders/{oid}/foundry"), body.clone());
        assert_eq!(r.status, 422, "{body}");
    }
}

#[test]
fn test_a_foundry_answer_the_engine_refuses_is_409_with_its_sentence() {
    let settings = Settings { foundry: "manual".into(), ..Settings::default() };
    let s = site_with(Some(settings), Machine::here(), &[]);
    let oid = at_the_foundry(&s);
    let shown = "ab".repeat(32);
    let r = s.post(&format!("/api/orders/{oid}/foundry"), json!({"accepted": true, "checksums": shown}));
    assert_eq!(r.status, 409);
    assert_eq!(r.detail(), "The foundry holds a file that was not signed: abababababab…");
}

// ───────────────────────── the council and the loops ─────────────────────────

#[test]
fn test_council_and_loops_start_empty() {
    let s = site();
    let oid = s.order();
    assert_eq!(s.get(&format!("/api/orders/{oid}/council")).json(), json!([]));
    assert_eq!(s.get("/api/loops").json(), json!([]));
}

// ───────────────────────── transcripts ─────────────────────────

fn transcript_folder(s: &Site, oid: &str) -> std::path::PathBuf {
    let folder = s.runs.join(oid).join("tasks").join("trace-ops").join("try-1");
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

#[test]
fn test_task_transcript_is_readable() {
    let s = site();
    let oid = s.order();
    let folder = transcript_folder(&s, &oid);
    let lines = [
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Tracing the model."}]}}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "trace-model",
                                                             "input": {"model": "tiny"}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "12 ops"}]}}),
        json!({"type": "result", "is_error": false, "result": "Traced 12 ops."}),
    ];
    let text: Vec<String> = lines.iter().map(|x| x.to_string()).collect();
    std::fs::write(folder.join("transcript.jsonl"), text.join("\n") + "\n").unwrap();
    let aid = s.store().start_attempt(&Attempt::new(&oid, "trace-ops", 1, 0, "maker", folder.display().to_string())).unwrap();

    let r = s.get(&format!("/api/orders/{oid}/attempts/{aid}/transcript?tail=200"));
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").starts_with("text/plain"));
    assert!(r.text().contains("Tracing the model."));
    assert!(r.text().contains("tool: trace-model"));
    assert!(r.text().contains("12 ops"));
    assert!(r.text().contains("result (done): Traced 12 ops."));

    let empty = s.store().start_attempt(&Attempt::new(&oid, "trace-ops", 2, 0, "maker", s.runs.join("nowhere").display().to_string()))
        .unwrap();
    assert_eq!(s.get(&format!("/api/orders/{oid}/attempts/{empty}/transcript")).status, 404);
    assert_eq!(s.get(&format!("/api/orders/{oid}/attempts/99999/transcript")).status, 404);
}

#[test]
fn test_checker_transcript_is_refused_with_403() {
    let s = site();
    let oid = s.order();
    let folder = transcript_folder(&s, &oid);
    std::fs::write(folder.join("transcript.txt"), "tool: Write\nfinal: wrote the hidden test\n").unwrap();
    let aid = s.store().start_attempt(&Attempt::new(&oid, "trace-ops", 1, 0, "checker", folder.display().to_string())).unwrap();
    let r = s.get(&format!("/api/orders/{oid}/attempts/{aid}/transcript"));
    assert_eq!(r.status, 403);
    assert_eq!(r.json(), json!({"detail": "Checker transcripts are not shown: they hold the sealed test."}));
    assert!(!r.text().contains("final: wrote"));
}

/// The whole file read at once, split as Python splits it, and the last `tail` lines or rendered lines (the reference).
fn reference_plain(bytes: &[u8], tail: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines = py_splitlines(&text);
    let kept = &lines[lines.len().saturating_sub(tail)..];
    with_break(&kept.join("\n"))
}

fn reference_jsonl(bytes: &[u8], tail: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let items = render_all(&py_splitlines(&text));
    let kept = &items[items.len().saturating_sub(tail)..];
    with_break(&kept.join("\n"))
}

fn with_break(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("{text}\n") }
}

#[test]
fn test_what_a_transcript_line_shows() {
    let lines = [
        "", "  ", "not json", "123", "[1]", "null",
        r#"{"type": "assistant", "message": {"content": [7, {"type": "text", "text": "Hi"}, {"type": "text", "text": 5}]}}"#,
        r#"{"type": "assistant", "message": "odd"}"#,
        r#"{"type": "user", "message": {"content": [{"type": "tool_result"}]}}"#,
        r#"{"type": "result", "is_error": 1, "result": null}"#,
    ];
    assert_eq!(render_all(&lines), ["not json", "123", "[1]", "null", "Hi", "result: ", "result (error): null"]);
}

/// A small generator with a fixed seed: the same files on every run.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const BREAKS: [&str; 12] = ["\n", "\r\n", "\r", "\x0b", "\x0c", "\x1c", "\u{85}", "\u{2028}", "\u{2029}", "\n\n", "", " "];
const PIECES: [&str; 9] = ["plain", "é", "😀", "ü ", "\u{fffd}", "tab\t", "{", "\"", "x"];

fn random_event(rng: &mut Rng) -> Value {
    let word = PIECES[rng.below(PIECES.len())].repeat(1 + rng.below(3));
    match rng.below(5) {
        0 => json!({"type": "assistant", "message": {"content": [{"type": "text", "text": word}, {"type": "tool_use",
                    "name": "run", "input": {"n": rng.below(9), "s": word}}]}}),
        1 => json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": word}]}}),
        2 => json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": {"k": rng.below(3)}}]}}),
        3 => json!({"type": "result", "is_error": rng.below(2) == 0, "result": word.repeat(rng.below(120))}),
        _ => json!({"type": "system", "message": null}),
    }
}

fn random_file(rng: &mut Rng) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..rng.below(40) {
        match rng.below(6) {
            0..=2 => out.extend(random_event(rng).to_string().into_bytes()),
            3 => out.extend(PIECES[rng.below(PIECES.len())].as_bytes()),
            4 => out.extend([0xff, 0xc3, 0xe2, 0x80, 0x80, 0x9f, 0xc2][..rng.below(7)].iter()),
            _ => out.extend(format!("  not json {}  ", rng.below(99)).into_bytes()),
        }
        out.extend(BREAKS[rng.below(BREAKS.len())].as_bytes());
    }
    out
}

#[test]
fn test_transcript_tail_matches_reading_everything() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for case in 0..200 {
        let bytes = random_file(&mut rng);
        std::fs::write(&path, &bytes).unwrap();
        for block in [1u64, 2, 3, 5, 8, 17, 64, 4096] {
            for tail in [1usize, 3, 50] {
                let got = jsonl_text(&mut Backward::with(&path, block, 1 << 40).unwrap(), tail).unwrap();
                assert_eq!(got, reference_jsonl(&bytes, tail), "case {case}, block {block}, tail {tail}");
                let got = plain_text(&mut Backward::with(&path, block, 1 << 40).unwrap(), tail).unwrap();
                assert_eq!(got, reference_plain(&bytes, tail), "plain: case {case}, block {block}, tail {tail}");
            }
        }
    }
}

fn long_file(dir: &std::path::Path, name: &str, content: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn test_a_json_line_up_to_16mb_is_parsed_whole() {
    let dir = tempfile::tempdir().unwrap();
    let text = "c".repeat(10 << 20);
    let line = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}).to_string();
    let path = long_file(dir.path(), "transcript.jsonl", format!("{line}\n").as_bytes());
    let got = jsonl_text(&mut Backward::open(&path).unwrap(), 1).unwrap();
    assert_eq!(got, format!("{text}\n"));
}

#[test]
fn test_a_longer_json_line_is_shown_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (prefix, suffix) = (r#"{"type":"assistant","text":""#, r#""}"#);
    let raw = format!("{prefix}{}{suffix}", "d".repeat((17 << 20) - prefix.len() - suffix.len()));
    assert_eq!(raw.len(), 17 << 20);
    let path = long_file(dir.path(), "transcript.jsonl", format!("{raw}\n").as_bytes());
    let got = jsonl_text(&mut Backward::open(&path).unwrap(), 1).unwrap();
    let shown: String = raw.chars().take(2000).collect();
    assert_eq!(got, format!("{shown} … (a line of 17 MB)\n"));
}

#[test]
fn test_a_text_line_over_1mb_is_cut_and_a_shorter_one_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let long = "b".repeat(2 << 20);
    let path = long_file(dir.path(), "transcript.txt", format!("{long}\nshort\n").as_bytes());
    let got = plain_text(&mut Backward::open(&path).unwrap(), 2).unwrap();
    assert_eq!(got, format!("{} … (a line of 2 MB)\nshort\n", "b".repeat(2000)));

    let exact = "c".repeat(1 << 20);
    let path = long_file(dir.path(), "exact.txt", format!("{exact}\n").as_bytes());
    assert_eq!(plain_text(&mut Backward::open(&path).unwrap(), 1).unwrap(), format!("{exact}\n"));
}

#[test]
fn test_the_reader_keeps_at_most_16mb_of_a_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = long_file(dir.path(), "transcript.txt", format!("{}\n", "e".repeat(40 << 20)).as_bytes());
    let line = Backward::open(&path).unwrap().next().unwrap().unwrap();
    assert_eq!(line.len, 40 << 20);
    assert_eq!(line.head.len(), 16 << 20);
    assert!(line.head.iter().all(|&b| b == b'e'));
}

#[test]
fn test_reading_stops_at_the_read_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    std::fs::write(&path, "x\n".repeat(1000)).unwrap();
    let lines: Vec<_> = Backward::with(&path, 16, 100).unwrap().collect::<std::io::Result<Vec<_>>>().unwrap();
    assert!(lines.len() >= 40 && lines.len() < 1000, "{}", lines.len());
    assert!(lines.iter().all(|l| l.head == b"x"));
}

#[test]
fn test_the_last_lines_are_taken_from_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    std::fs::write(&path, "first\nsecond\nthird\n").unwrap();
    assert_eq!(plain_text(&mut Backward::open(&path).unwrap(), 2).unwrap(), "second\nthird\n");
}

#[test]
fn test_reading_past_the_limit_says_older_lines_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = long_file(dir.path(), "transcript.txt", "x\n".repeat(1000).as_bytes());
    let got = plain_text(&mut Backward::with(&path, 16, 100).unwrap(), 500).unwrap();
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(lines[0], "(older lines are left out)");
    assert!(lines.len() > 20 && lines.len() < 500, "{}", lines.len());
    assert!(lines[1..].iter().all(|l| *l == "x"));

    let enough = plain_text(&mut Backward::with(&path, 16, 100).unwrap(), 5).unwrap();
    assert_eq!(enough, "x\nx\nx\nx\nx\n");
    let whole = plain_text(&mut Backward::with(&path, 16, 1 << 40).unwrap(), 2000).unwrap();
    assert_eq!(whole.lines().count(), 1000);
}

#[test]
fn test_covers_and_rungs_come_from_the_engine() {
    let s = site();
    let oid = s.order();
    let covers = s.eng().covers(&oid, "sign-access").unwrap();
    assert!(!covers.is_empty());
    assert_eq!(s.get(&format!("/api/orders/{oid}/covers/sign-access")).json(), json!(covers));
    assert_eq!(s.get(&format!("/api/orders/{oid}/covers/no-such-task")).status, 404);
    assert_eq!(s.get(&format!("/api/orders/{oid}/rungs")).json(), json!(s.eng().rung_gaps(&oid).unwrap()));
}
