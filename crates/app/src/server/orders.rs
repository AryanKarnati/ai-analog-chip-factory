//! Orders: placing, changing, starting and pausing them, their settings, their snapshot, and the bundle for the foundry.

use super::pages::file_answer;
use super::settings::{merged_settings, settings_view, with_note};
use super::{App, PlainBody, Refusal, Reply, answer, work};
use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use axum::routing::{get, post, put};
use factory_core::contracts::OrderStatus;
use factory_core::presets::{order_form, settings_preset};
use factory_core::{Error, py};
use serde_json::{Value, json};
use std::collections::HashMap;
use chrono::{DateTime, Datelike, Local, Timelike};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const NO_BUNDLE: &str = "There is no bundle yet. It is made after the tapeout signature.";
/// A file this big or bigger is written in the zip64 format (the zip's own limit is 4 GB).
const ZIP64_FROM: u64 = 4 << 30;
const ORDER_SETTINGS_NOTE: &str = "These settings apply to this order from its next runs on. Its caps change now.";

/// GET and POST /api/orders; GET /api/orders/{oid}; PUT …/form, …/settings; POST …/retry, …/start, …/resume, …/pause;
/// GET …/covers/{tid}, …/rungs, …/bundle, …/spec, …/snapshot; GET /api/preflight
pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/orders", get(list_orders).post(create_order))
        .route("/api/orders/{oid}", get(get_order))
        .route("/api/orders/{oid}/form", put(change_form))
        .route("/api/orders/{oid}/settings", put(put_order_settings))
        .route("/api/orders/{oid}/retry", post(retry))
        .route("/api/orders/{oid}/start", post(start))
        .route("/api/orders/{oid}/resume", post(resume))
        .route("/api/orders/{oid}/pause", post(pause))
        .route("/api/orders/{oid}/covers/{tid}", get(covers))
        .route("/api/orders/{oid}/rungs", get(rungs))
        .route("/api/orders/{oid}/bundle", get(bundle))
        .route("/api/orders/{oid}/spec", get(spec))
        .route("/api/orders/{oid}/snapshot", get(snapshot))
        .route("/api/preflight", get(preflight))
}

async fn list_orders(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| {
        let mut out = Vec::new();
        for order in app.factory.store.list_orders()? {
            let tasks = app.factory.engine.task_defs(&order.id)?.len();
            let counts = counts(app, &order.id)?;
            out.push(json!({"id": order.id, "name": order.name, "status": order.status.as_str(),
                            "created_at": order.created_at, "counts": counts, "tasks": tasks}));
        }
        Ok(Value::Array(out))
    })
    .await
}

async fn create_order(State(app): State<Arc<App>>, PlainBody(body): PlainBody) -> Reply<Json<Value>> {
    answer(app, move |app| {
        let form = order_form(&Value::Object(body)).map_err(bad_request)?;
        let id = app.factory.engine.place_order(&form).map_err(bad_request)?;
        Ok(json!({"id": id}))
    })
    .await
}

async fn get_order(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| order_view(app, &oid)).await
}

async fn change_form(State(app): State<Arc<App>>, Path(oid): Path<String>, PlainBody(body): PlainBody) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        let form = order_form(&Value::Object(body)).map_err(bad_request)?;
        let changed = app.factory.engine.change_order(&oid, &form)?;
        Ok(json!({"ok": true, "changed": changed}))
    })
    .await
}

async fn put_order_settings(
    State(app): State<Arc<App>>,
    Path(oid): Path<String>,
    PlainBody(body): PlainBody,
) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        let current = app.factory.engine.order_settings(&oid)?;
        let new = merged_settings(&current, &body)?;
        app.factory.engine.update_order_settings(&oid, &new)?;
        Ok(with_note(settings_view(&new), ORDER_SETTINGS_NOTE))
    })
    .await
}

async fn retry(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        app.factory.engine.clear_hold(&oid)?;
        Ok(json!({"ok": true}))
    })
    .await
}

async fn start(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| set_status(app, &oid, OrderStatus::Running)).await
}

async fn resume(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| set_status(app, &oid, OrderStatus::Running)).await
}

async fn pause(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| set_status(app, &oid, OrderStatus::Paused)).await
}

async fn covers(State(app): State<Arc<App>>, Path((oid, tid)): Path<(String, String)>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_task(&oid, &tid)?;
        Ok(Value::Array(app.factory.engine.covers(&oid, &tid)?))
    })
    .await
}

async fn rungs(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        Ok(Value::Array(app.factory.engine.rung_gaps(&oid)?))
    })
    .await
}

async fn spec(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        app.need_order(&oid)?;
        Ok(app.factory.engine.order_spec(&oid)?)
    })
    .await
}

async fn snapshot(
    State(app): State<Arc<App>>,
    Path(oid): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<Json<Value>> {
    let after = whole_query(&query, "after", 0)?;
    answer(app, move |app| {
        app.need_order(&oid)?;
        let mut snap = app.factory.engine.snapshot(&oid, after)?;
        let spent = app.factory.engine.spent(&oid)?;
        let order_cap = app.factory.engine.order_settings(&oid)?.order_cap_usd;
        let hold = app.factory.engine.holding(&oid);
        if let Some(map) = snap.as_object_mut() {
            map.insert("spent_usd".into(), json!(spent));          // the total over every run, not this run's
            map.insert("order_cap_usd".into(), json!(order_cap));
            map.insert("hold".into(), json!(hold));
        }
        Ok(snap)
    })
    .await
}

async fn preflight(State(app): State<Arc<App>>, Query(query): Query<HashMap<String, String>>) -> Reply<Json<Value>> {
    let order = query.get("order").filter(|o| !o.is_empty()).cloned();
    answer(app, move |app| {
        let (settings, form) = match &order {
            Some(oid) => {
                let row = app.need_order(oid)?;
                (app.factory.engine.order_settings(oid)?, Some(row.form))
            }
            None => {
                let current = app.factory.engine.settings();
                // the settings page asks what a live order would need
                let settings = if current.live() { current } else { settings_preset("live").unwrap_or(current) };
                (settings, None)
            }
        };
        let items = app.factory.machine.preflight(&settings, form.as_ref());
        let ready = items.iter().all(|item| item.get("ok").is_some_and(py::truthy));
        Ok(json!({"items": items, "ready": ready}))
    })
    .await
}

async fn bundle(State(app): State<Arc<App>>, Path(oid): Path<String>) -> Reply<Response> {
    work(app, move |app| {
        app.need_order(&oid)?;
        let folder = app.factory.runs_dir.join(&oid).join("tasks").join("foundry-accept");
        let folder = newest_bundle(&folder).ok_or_else(|| Refusal::new(404, NO_BUNDLE))?;
        // the zip is removed when this ends, whatever happened
        let temp = tempfile::Builder::new().suffix(".zip").tempfile()?;
        zip_folder(&folder, temp.path())?;
        file_answer(temp.path(), Some(&format!("{oid}-bundle.zip")))
    })
    .await
}

/// Sets an order running or paused. Nothing happens when it already has that status, as in the Python server.
fn set_status(app: &App, oid: &str, target: OrderStatus) -> Reply<Value> {
    let order = app.need_order(oid)?;
    if order.status != target {
        if target == OrderStatus::Running {
            app.factory.start_order(oid)?;
            app.factory.check_machine_soon(oid);
        } else {
            app.factory.engine.set_order_status(oid, target, "")?;
        }
    }
    let now = app.need_order(oid)?;
    Ok(json!({"id": oid, "status": now.status.as_str()}))
}

/// The order's view: its settings, its counts, what it has spent, and whether it is held.
fn order_view(app: &App, oid: &str) -> Reply<Value> {
    let order = app.need_order(oid)?;
    let settings = app.factory.engine.order_settings(oid)?;
    let counts = counts(app, oid)?;
    let spent = app.factory.engine.spent(oid)?;
    Ok(json!({
        "id": order.id,
        "name": order.name,
        "status": order.status.as_str(),
        "note": order.note,
        "created_at": order.created_at,
        "finished_at": order.finished_at,
        "form": order.form,
        "counts": counts,
        "spent_usd": spent,
        "settings": settings_view(&settings),
        "live": settings.live(),
        "hold": app.factory.engine.holding(oid),
    }))
}

/// The number of tasks in each state, as the snapshot counts them.
fn counts(app: &App, oid: &str) -> Reply<Value> {
    let snap = app.factory.engine.snapshot(oid, 1 << 62)?;
    Ok(snap.get("counts").cloned().unwrap_or(Value::Null))
}

/// A bad order form (or a name that is not there) is a 400: the form itself is wrong, not the order.
fn bad_request(e: Error) -> Refusal {
    match e {
        Error::Invalid(text) => Refusal::new(400, text),
        other => other.into(),
    }
}

/// A whole number from the query. Absent: the default. One that cannot be read is a 422 with a sentence.
fn whole_query(query: &HashMap<String, String>, key: &str, default: i64) -> Reply<i64> {
    let Some(text) = query.get(key) else { return Ok(default) };
    let n: i128 = text
        .trim()
        .parse()
        .map_err(|_| Refusal::new(422, format!("The parameter {key} must be a whole number.")))?;
    Ok(i64::try_from(n).unwrap_or(if n < 0 { i64::MIN } else { i64::MAX }))
}

/// The bundle-<n> folder with the highest n. Symlinks are never followed.
fn newest_bundle(folder: &FsPath) -> Option<PathBuf> {
    if !is_real_dir(folder) {
        return None;
    }
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let Some(n) = name.to_str().and_then(bundle_number) else { continue };
        if is_real_dir(&path) && best.as_ref().is_none_or(|(top, _)| n > *top) {
            best = Some((n, path));
        }
    }
    best.map(|(_, path)| path)
}

/// n of a name that is exactly "bundle-<n>".
fn bundle_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("bundle-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// A folder that is there, and is not a link.
fn is_real_dir(path: &FsPath) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// Zips every regular file under `folder`. Symlinks, inside or pointing out, are left out. Each file keeps its time and its
/// permission bits, as Python's zipfile writes them.
fn zip_folder(folder: &FsPath, dest: &FsPath) -> io::Result<()> {
    let mut files = Vec::new();
    collect_files(folder, folder, &mut files)?;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(dest)?);
    for (name, path, meta) in files {
        zip.start_file(name, file_options(&meta)).map_err(io::Error::other)?;
        io::copy(&mut std::fs::File::open(path)?, &mut zip)?;
    }
    zip.finish().map_err(io::Error::other)?;
    Ok(())
}

/// The options of one file in the zip: deflated, with its local time and permission bits. Only a file of 4 GB or more is
/// written in the zip64 format.
fn file_options(meta: &std::fs::Metadata) -> zip::write::SimpleFileOptions {
    let mut options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(meta.len() >= ZIP64_FROM)
        .unix_permissions(meta.permissions().mode());
    if let Some(time) = meta.modified().ok().and_then(dos_time) {
        options = options.last_modified_time(time);
    }
    options
}

/// A time as the zip stores it: local time, to the second. None when the zip cannot hold it (it holds 1980 to 2107).
fn dos_time(time: SystemTime) -> Option<zip::DateTime> {
    let local: DateTime<Local> = time.into();
    zip::DateTime::from_date_and_time(
        u16::try_from(local.year()).ok()?,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    )
    .ok()
}

/// The regular files under `dir`, with their names inside the zip (always "/"-separated) and their metadata.
fn collect_files(root: &FsPath, dir: &FsPath, out: &mut Vec<(String, PathBuf, std::fs::Metadata)>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let name = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>();
                out.push((name.join("/"), path, meta));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "orders_tests.rs"]
mod tests;
