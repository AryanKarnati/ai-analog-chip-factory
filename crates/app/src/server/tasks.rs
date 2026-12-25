//! One order's tasks, pages and files; the signatures and the foundry's answer; the council and the loops (DESIGN.md §8.2).

use super::pages::file_answer;
use super::transcripts;
use super::{App, Body, Refusal, Reply, answer, work};
use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post};
use factory_core::contracts::{Entry, FOUNDRY_LEASE, PAGES, Status};
use factory_core::store::Find;
use factory_core::{py, util};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Component, Path as FsPath};
use std::sync::Arc;

const DOWNLOAD_SUFFIXES: [&str; 6] = [".html", ".htm", ".xhtml", ".xml", ".svg", ".js"];
const FILE_REFUSED: &str = "Only files inside the order's pages folder can be read.";
const SIGN_NAME_NEEDED: &str = "Type your name to sign.";
const FOUNDRY_NONE: &str = "Nothing is waiting for the foundry.";

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/orders/{oid}/tasks", get(list_tasks))
        .route("/api/orders/{oid}/tasks/{tid}", get(task_detail))
        .route("/api/orders/{oid}/attempts/{aid}/transcript", get(transcripts::transcript))
        .route("/api/orders/{oid}/pages/{page}", get(page_entries))
        .route("/api/orders/{oid}/pages/{page}/history", get(page_history))
        .route("/api/orders/{oid}/files/{*path}", get(order_file))
        .route("/api/orders/{oid}/sign/{tid}", post(sign))
        .route("/api/orders/{oid}/redo/{tid}", post(redo))
        .route("/api/orders/{oid}/foundry", post(foundry))
        .route("/api/orders/{oid}/council", get(council))
        .route("/api/loops", get(loops))
}

/// A whole number from the query string, or a 422 (what FastAPI says for an int parameter that is not one).
pub(super) fn int_param(query: &HashMap<String, String>, name: &str, default: i64) -> Reply<i64> {
    match query.get(name) {
        None => Ok(default),
        Some(text) => text.trim().parse().map_err(|_| Refusal::new(422, format!("{name} must be a whole number."))),
    }
}

/// The entries that may leave the server: never a hidden one; the rest as they are.
fn public_entries(entries: &[Entry]) -> Value {
    Value::Array(entries.iter().filter(|e| !e.hidden).map(|e| e.to_value(true)).collect())
}

/// Every entry with its hidden value sealed (for the task's own page, where the person may see that a test exists).
fn sealed_entries(entries: &[Entry]) -> Value {
    Value::Array(entries.iter().map(|e| e.to_value(true)).collect())
}

fn need_page(page: &str) -> Reply<()> {
    if PAGES.contains(&page) {
        return Ok(());
    }
    Err(Refusal::new(404, format!("There is no page named {page}. The pages are: {}.", PAGES.join(", "))))
}

/// GET /api/orders/{oid}/tasks: each task's definition and state.
async fn list_tasks(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        let engine = &app.factory.engine;
        let mut rows = Vec::new();
        for (tid, def) in engine.task_defs(&oid)? {
            rows.push(json!({"def": def.to_value(), "state": engine.state(&oid, &tid)?.to_value()}));
        }
        Ok(Value::Array(rows))
    })
    .await
}

/// GET /api/orders/{oid}/tasks/{tid}: one task with its attempts, its entries, its tests, its journal and its council.
async fn task_detail(State(app): State<Arc<App>>, Path((oid, tid)): Path<(String, String)>) -> Reply<Json<Value>> {
    answer(app, move |app| task_detail_value(app, &oid, &tid)).await
}

fn task_detail_value(app: &App, oid: &str, tid: &str) -> Reply<Value> {
    app.need_task(oid, tid)?;
    let (engine, store) = (&app.factory.engine, &app.factory.store);
    let mut entries = Vec::new();
    for page in PAGES {
        entries.extend(store.entries(oid, page, Find { author: Some(tid), include_hidden: true, ..Find::default() })?);
    }
    let tests = store.entries(oid, "tests", Find { prefix: Some(&format!("{tid}/")), include_hidden: true, ..Find::default() })?;
    let journal = store.entries(oid, "journal", Find { prefix: Some(&format!("{tid}/")), include_hidden: true, ..Find::default() })?;
    let state = engine.state(oid, tid)?;
    Ok(json!({
        "def": engine.task_def(oid, tid)?.to_value(),
        "state": state.to_value(),
        "attempts": store.attempts(oid, Some(tid))?,
        "entries": sealed_entries(&entries),
        "tests": sealed_entries(&tests),
        "journal": sealed_entries(&journal),
        "council": store.council(oid, Some(tid))?,
        "inputs": state.inputs,
    }))
}

/// GET /api/orders/{oid}/pages/{page}?prefix=&versions=: the entries of a page, newest version of each key unless `versions`.
async fn page_entries(
    State(app): State<Arc<App>>,
    Path((oid, page)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<Json<Value>> {
    let prefix = query.get("prefix").cloned().unwrap_or_default();
    let versions = int_param(&query, "versions", 0)?;
    answer(app, move |app| {
        app.need_order(&oid)?;
        need_page(&page)?;
        let find = Find {
            prefix: Some(prefix.as_str()).filter(|p| !p.is_empty()),
            all_versions: versions != 0,
            ..Find::default()
        };
        Ok(public_entries(&app.factory.store.entries(&oid, &page, find)?))
    })
    .await
}

/// GET /api/orders/{oid}/pages/{page}/history?key=: every public version of one key, oldest first.
async fn page_history(
    State(app): State<Arc<App>>,
    Path((oid, page)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<Json<Value>> {
    let key = query.get("key").cloned().unwrap_or_default();
    answer(app, move |app| {
        app.need_order(&oid)?;
        need_page(&page)?;
        Ok(public_entries(&app.factory.store.history(&oid, &page, &key, false)?))
    })
    .await
}

/// GET /api/orders/{oid}/files/{path}: a file inside the order's pages folder. What a browser would run is sent as a download.
async fn order_file(State(app): State<Arc<App>>, Path((oid, path)): Path<(String, String)>) -> Reply<Response> {
    work(app, move |app| order_file_answer(app, &oid, &path)).await
}

fn order_file_answer(app: &App, oid: &str, path: &str) -> Reply<Response> {
    app.need_order(oid)?;
    let root = util::realpath(&app.factory.runs_dir.join(oid).join("pages"));
    let relative = FsPath::new(path);
    if relative.is_absolute() || relative.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Refusal::new(403, FILE_REFUSED));
    }
    let target = util::realpath(&root.join(relative));
    if target == root || !target.starts_with(&root) {
        return Err(Refusal::new(403, FILE_REFUSED));
    }
    if !target.is_file() {
        return Err(Refusal::new(404, format!("There is no file at {path}.")));
    }
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let download = target.extension().is_some_and(|e| {
        let suffix = format!(".{}", e.to_string_lossy().to_ascii_lowercase());
        DOWNLOAD_SUFFIXES.contains(&suffix.as_str())
    });
    file_answer(&target, download.then_some(name.as_str()))
}

/// POST /api/orders/{oid}/sign/{tid}: a person signs a person task, with the name they type.
async fn sign(State(app): State<Arc<App>>, Path((oid, tid)): Path<(String, String)>, body: Body<true>) -> Reply<Json<Value>> {
    answer(app, move |app| sign_answer(app, &oid, &tid, &body.0)).await
}

fn sign_answer(app: &App, oid: &str, tid: &str, body: &Map<String, Value>) -> Reply<Value> {
    app.need_task(oid, tid)?;
    let signer = text_field(body, "signer");
    let signer = factory_core::py::strip(&signer);
    if signer.is_empty() {
        return Err(Refusal::new(422, SIGN_NAME_NEEDED));
    }
    let seen = covers_field(body, "covers", "Covers")?;
    let decided = covers_field(body, "decisions", "Decisions")?;
    app.factory.engine.sign(oid, tid, signer, &text_field(body, "note"), seen.as_ref(), decided.as_ref())?;
    Ok(json!({"ok": true, "task": tid}))
}

/// POST /api/orders/{oid}/redo/{tid} {"reason"}: the owner sends a finished task back; its maker reads the reason.
async fn redo(State(app): State<Arc<App>>, Path((oid, tid)): Path<(String, String)>, body: Body<true>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_task(&oid, &tid)?;
        app.factory.engine.send_back(&oid, &tid, &text_field(&body.0, "reason"))?;
        Ok(json!({"ok": true, "task": tid}))
    })
    .await
}

/// Python's `str(body.get(key) or "")`.
fn text_field(body: &Map<String, Value>, key: &str) -> String {
    match body.get(key) {
        Some(value) if py::truthy(value) => py::str_of(value),
        _ => String::new(),
    }
}

/// The `covers` or `decisions` of a signature: None when absent or null, else {task: whole version}, or a 422.
fn covers_field(body: &Map<String, Value>, key: &str, name: &str) -> Reply<Option<IndexMap<String, i64>>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => whole_versions(value).map(Some).ok_or_else(|| {
            Refusal::new(422, format!("{name} must be an object that maps each task to a whole version number."))
        }),
    }
}

fn whole_versions(value: &Value) -> Option<IndexMap<String, i64>> {
    let Value::Object(map) = value else { return None };
    map.iter().map(|(task, v)| v.as_i64().filter(|n| *n >= 0).map(|n| (task.clone(), n))).collect()
}

/// POST /api/orders/{oid}/foundry: the foundry's answer about the files that wait for it.
async fn foundry(State(app): State<Arc<App>>, Path(oid): Path<String>, body: Body<false>) -> Reply<Json<Value>> {
    answer(app, move |app| foundry_answer(app, &oid, &body.0)).await
}

fn foundry_answer(app: &App, oid: &str, body: &Map<String, Value>) -> Reply<Value> {
    app.need_order(oid)?;
    let Some(accepted) = body.get("accepted").and_then(Value::as_bool) else {
        return Err(Refusal::new(422, "Say whether the foundry accepted the files (true or false)."));
    };
    let checksums = match body.get("checksums") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return Err(Refusal::new(422, "The checksums are text, one SHA-256 checksum per line.")),
    };
    let none_shown = match body.get("none_shown") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(Refusal::new(422, "Say whether the foundry shows no checksums (true or false).")),
    };
    let waiting = app
        .factory
        .store
        .list_states(oid)?
        .into_iter()
        .find(|s| s.status == Status::Active && s.lease.as_deref() == Some(FOUNDRY_LEASE))
        .ok_or_else(|| Refusal::new(409, FOUNDRY_NONE))?;
    let report = text_field(body, "report");
    app.factory.engine.foundry_result(oid, &waiting.task_id, accepted, &report, checksums, none_shown)?;
    Ok(json!({"ok": true, "task": waiting.task_id}))
}

/// GET /api/orders/{oid}/council: every council record of the order.
async fn council(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        Ok(json!(app.factory.store.council(&oid, None)?))
    })
    .await
}

/// GET /api/loops: what each loop is doing.
async fn loops(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| Ok(json!(app.pool.status()))).await
}

#[cfg(test)]
#[path = "tasks_tests.rs"]
mod tests;
