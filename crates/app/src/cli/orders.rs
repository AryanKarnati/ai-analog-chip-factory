//! The commands that read or change one order: order, status, sign, foundry, change, show.

use super::{Change, Console, Foundry, Order, Sign, no_order};
use crate::factory::Factory;
use chrono::{Local, TimeZone};
use factory_core::contracts::{Entry, FOUNDRY_LEASE, OrderRow, PAGES, RESERVED_NAMES, Status};
use factory_core::presets::{order_form, settings_preset};
use factory_core::store::Find;
use factory_core::util::{now, realpath};
use factory_core::{Error, Result, py};
use indexmap::IndexMap;
use serde_json::{Value, json};

const FOUNDRY_NONE: &str = "Nothing is waiting for the foundry.";

/// Each prints for the person. True: exit code 0. False: exit code 1, and why was printed. An error: `execute` prints it.
pub fn order(args: &Order, f: &Factory, con: &mut Console) -> Result<bool> {
    let form = order_form(&json!({"preset": args.preset, "name": args.name, "model_path": args.model_path}))?;
    let oid = if args.live { place_live(f, &form)? } else { f.engine.place_order(&form)? };
    con.say(oid);
    Ok(true)
}

/// Places the order with the live settings. The factory's own settings go back afterwards, whatever happened.
fn place_live(f: &Factory, form: &Value) -> Result<String> {
    let live = settings_preset("live").ok_or_else(|| Error::other("There is no live settings preset."))?;
    let own = f.engine.settings();
    let set = f.engine.update_settings(&live);
    let placed = set.and_then(|()| f.engine.place_order(form));
    let restored = f.engine.update_settings(&own);
    let oid = placed?;
    restored?;
    Ok(oid)
}

pub fn status(order: &str, f: &Factory, con: &mut Console) -> Result<bool> {
    let o = need_order(f, order)?;
    let snap = f.engine.snapshot(order, i64::MAX)?;
    let c = &snap["counts"];
    con.say(format!("{} ({}): {}", o.name, o.id, o.status.as_str()));
    if let Some(note) = o.note.as_deref().filter(|n| !n.is_empty()) {
        con.say(note);
    }
    con.say(format!(
        "done {} · active {} · ready {} · blocked {} · person {}",
        c["done"], c["active"], c["ready"], c["blocked"], c["person"]
    ));
    con.say(format!("Spent ${:.2}", f.engine.spent(order)?));
    for w in snap["waiting"].as_array().into_iter().flatten() {
        if text(w, "kind") == "sign" {
            con.say(format!("Waiting for a signature: {} ({})", text(w, "task"), text(w, "label")));
        } else {
            con.say(format!("Waiting for the foundry: {}", text(w, "task")));
        }
    }
    con.say("Last events:");
    for e in f.store.events(order, 0, 10, true)? {
        let line = json!({"ts": e.ts, "kind": e.kind, "task_id": e.task_id, "message": e.message});
        con.say(format!("  {}", event_line(&line)));
    }
    Ok(true)
}

pub fn sign(args: &Sign, f: &Factory, con: &mut Console) -> Result<bool> {
    sign_with(args, f, con, &|order, task, signer, note, seen, seen_decisions| {
        f.engine.sign(order, task, signer, note, seen, seen_decisions)
    })
}

/// The engine's `sign`: the order, the task, the signer and note, and what the person read (each need's version and the
/// number of council decisions about it).
type EngineSign<'a> = dyn Fn(&str, &str, &str, &str, Option<&IndexMap<String, i64>>, Option<&IndexMap<String, i64>>) -> Result<()> + 'a;

/// `sign`, with the engine's call given by the caller (the tests record what it receives).
fn sign_with(args: &Sign, f: &Factory, con: &mut Console, engine_sign: &EngineSign) -> Result<bool> {
    need_order(f, &args.order)?;
    if !f.engine.task_defs(&args.order)?.contains_key(&args.task) {
        con.complain(format!("There is no task named {} in order {}.", args.task, args.order));
        return Ok(false);
    }
    // show what is signed, then sign exactly those versions: a need posted again in between is refused
    let covers = f.engine.covers(&args.order, &args.task)?;
    for c in &covers {
        let files = c["files"].as_array().map_or(0, Vec::len);
        let plural = if files == 1 { "" } else { "s" };
        con.say(format!("{}: version {}, {files} file{plural}", text(c, "name"), py::str_of(&c["version"])));
    }
    let versions: IndexMap<String, i64> = covers.iter().map(|c| (text(c, "task"), int(c, "version"))).collect();
    let decisions: IndexMap<String, i64> = covers.iter().map(|c| (text(c, "task"), int(c, "decisions"))).collect();
    engine_sign(&args.order, &args.task, &args.name, &args.note, Some(&versions), Some(&decisions))?;
    con.say(format!("{} is signed by {}.", args.task, args.name));
    Ok(true)
}

pub fn foundry(args: &Foundry, f: &Factory, con: &mut Console) -> Result<bool> {
    need_order(f, &args.order)?;
    let waiting: Vec<String> = f
        .store
        .list_states(&args.order)?
        .into_iter()
        .filter(|s| s.status == Status::Active && s.lease.as_deref() == Some(FOUNDRY_LEASE))
        .map(|s| s.task_id)
        .collect();
    let Some(task) = waiting.into_iter().next() else {
        con.complain(FOUNDRY_NONE);
        return Ok(false);
    };
    let checksums = match args.checksums.as_ref().filter(|p| !p.as_os_str().is_empty()) {
        None => None,
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(_) => {
                con.complain(format!("There is no readable checksums file at {}.", path.display()));
                return Ok(false);
            }
        },
    };
    let accepted = args.accept;
    f.engine.foundry_result(&args.order, &task, accepted, &args.report, checksums.as_deref(), args.no_checksums)?;
    let verdict = if accepted { "accepted" } else { "rejected" };
    con.say(format!("The foundry {verdict} the files for {task}."));
    Ok(true)
}

pub fn change(args: &Change, f: &Factory, con: &mut Console) -> Result<bool> {
    let o = need_order(f, &args.order)?;
    let mut form = o.form.clone();
    for item in &args.set {
        let Some((name, raw)) = item.split_once('=') else {
            return Err(Error::invalid(format!(
                "--set needs FIELD=VALUE, for example targets.tokens_per_s=10000. Got: {item}")));
        };
        set_field(&mut form, name.trim(), json_or_text(raw))?;
    }
    let changed = f.engine.change_order(&args.order, &order_form(&form)?)?;
    con.say(if changed.is_empty() { "Nothing was changed.".to_string() } else { format!("Changed: {}.", changed.join(", ")) });
    Ok(true)
}

pub fn show(order: &str, task: Option<&str>, f: &Factory, con: &mut Console) -> Result<bool> {
    need_order(f, order)?;
    let Some(task) = task else { return show_done(order, f, con) };
    if !f.engine.task_defs(order)?.contains_key(task) {
        con.complain(format!("There is no task named {task} in order {order}."));
        return Ok(false);
    }
    show_task(order, task, f, con)
}

/// One line of an order's log: clock, kind, task and message. `event`: `{"ts", "kind", "task_id", "message"}`.
pub fn event_line(event: &Value) -> String {
    let ts = event["ts"].as_f64().filter(|t| *t != 0.0).unwrap_or_else(now);
    let clock = Local.timestamp_opt(ts as i64, 0).single().unwrap_or_else(Local::now).format("%H:%M:%S");
    let task = if py::truthy(&event["task_id"]) { format!(" [{}]", py::str_of(&event["task_id"])) } else { String::new() };
    let kind = event.get("kind").map(py::str_of).unwrap_or_default();
    let message = event.get("message").map(py::str_of).unwrap_or_default();
    format!("{clock} {kind:<8}{task} {message}")
}

fn need_order(f: &Factory, id: &str) -> Result<OrderRow> {
    f.store.get_order(id)?.ok_or_else(|| no_order(id))
}

/// Sets one field of an order form. A target is named with its dot: targets.tokens_per_s.
fn set_field(form: &mut Value, dotted: &str, value: Value) -> Result<()> {
    let path: Vec<&str> = dotted.split('.').collect();
    if !matches!(lookup(form, &path), Some(v) if !v.is_object()) {
        return Err(Error::invalid(format!(
            "There is no field named {dotted} in an order. The fields are: {}.",
            field_names(form).join(", "))));
    }
    if let Some(slot) = lookup_mut(form, &path) {
        *slot = value;
    }
    Ok(())
}

fn lookup<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |v, key| v.as_object()?.get(*key))
}

fn lookup_mut<'a>(value: &'a mut Value, path: &[&str]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |v, key| v.as_object_mut()?.get_mut(*key))
}

/// The names a person may set: every field, and each target as targets.<name>.
fn field_names(form: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for (key, value) in form.as_object().into_iter().flatten() {
        match value.as_object() {
            Some(targets) if key == "targets" => names.extend(targets.keys().map(|t| format!("targets.{t}"))),
            _ => names.push(key.clone()),
        }
    }
    names
}

/// A number, true or false and a list are read as JSON; anything else stays text. NaN and the infinities stay text too:
/// read as JSON they would become null without a word.
fn json_or_text(raw: &str) -> Value {
    let word = raw.trim();
    if matches!(word, "NaN" | "Infinity" | "-Infinity") {
        return json!(raw);
    }
    match py::loads(raw) {
        Ok(Value::Null) if word == "null" => Value::Null,
        // Python reads a number too large for a float as infinity, and that becomes null here: keep the text instead
        Ok(value) if !has_null(&value) => value,
        _ => json!(raw),
    }
}

fn has_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(has_null),
        Value::Object(map) => map.values().any(has_null),
        _ => false,
    }
}

fn show_done(oid: &str, f: &Factory, con: &mut Console) -> Result<bool> {
    let mut done = Vec::new();
    for tid in f.engine.task_defs(oid)?.keys() {
        if f.engine.state(oid, tid)?.status == Status::Done {
            done.push(tid.clone());
        }
    }
    if done.is_empty() {
        con.say("No task is done yet.");
        return Ok(true);
    }
    for tid in done {
        con.say(format!("{} ({tid})", f.engine.task_def(oid, &tid)?.name));
        let summary = summary(f, oid, &tid)?;
        con.say(format!("  {}", if summary.is_empty() { "No summary." } else { summary.as_str() }));
    }
    Ok(true)
}

fn show_task(oid: &str, tid: &str, f: &Factory, con: &mut Console) -> Result<bool> {
    let d = f.engine.task_def(oid, tid)?;
    let st = f.engine.state(oid, tid)?;
    con.say(format!("{} ({tid}): {}", d.name, status_word(st.status.as_str())));
    let summary = summary(f, oid, tid)?;
    con.say(format!("Summary: {}", if summary.is_empty() { "none yet." } else { summary.as_str() }));

    let entries = own_entries(f, oid, tid)?;
    let numbers: Vec<(&str, &Entry)> =
        entries.iter().filter_map(|e| number_name(&e.key, tid).map(|name| (name, e))).collect();
    con.say(if numbers.is_empty() { "Numbers: none posted." } else { "Numbers:" });
    for (name, e) in numbers {
        let unit = e.unit.as_deref().filter(|u| !u.is_empty()).map(|u| format!(" {u}")).unwrap_or_default();
        let rung = rung_label(f, e.rung.as_deref());
        con.say(format!("  {name} = {}{unit} (rung {rung})", py::str_of(&e.value)));
    }

    let files: Vec<String> = entries
        .iter()
        .filter(|e| e.key.ends_with("/artifacts") && e.value.is_object())
        .flat_map(|e| e.value["files"].as_array().into_iter().flatten())
        .filter_map(|file| file["path"].as_str().filter(|p| !p.is_empty()))
        .map(|path| realpath(&f.runs_dir.join(oid).join(path)).display().to_string())
        .collect();
    con.say(if files.is_empty() { "Files: none posted." } else { "Files:" });
    for path in files {
        con.say(format!("  {path}"));
    }
    Ok(true)
}

/// The public entries a task wrote, on every page.
fn own_entries(f: &Factory, oid: &str, tid: &str) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    for page in PAGES {
        out.extend(f.store.entries(oid, page, Find { author: Some(tid), ..Default::default() })?);
    }
    Ok(out)
}

/// The name of a number a task posted under its own key: `tid/name`, but not a reserved name or a deeper key.
fn number_name<'a>(key: &'a str, tid: &str) -> Option<&'a str> {
    let name = key.strip_prefix(tid)?.strip_prefix('/')?;
    (!name.contains('/') && !RESERVED_NAMES.contains(&name)).then_some(name)
}

/// The rung's name from the blueprint, or the rung as it is when the blueprint does not name it.
fn rung_label(f: &Factory, rung: Option<&str>) -> String {
    let Some(rung) = rung.filter(|r| !r.is_empty()) else { return "none".into() };
    let named = f.blueprint.raw["rungs"].as_array().into_iter().flatten().find(|r| r["id"].as_str() == Some(rung));
    named.and_then(|r| r["name"].as_str()).unwrap_or(rung).to_string()
}

/// The task's summary (its home page's `tid/summary`), or "" when it has none.
fn summary(f: &Factory, oid: &str, tid: &str) -> Result<String> {
    let Some(home) = f.engine.home_page(oid, tid)? else { return Ok(String::new()) };
    let row = f.store.latest(oid, &home, &format!("{tid}/summary"))?;
    Ok(row.filter(|e| py::truthy(&e.value)).map(|e| py::str_of(&e.value)).unwrap_or_default())
}

fn status_word(status: &str) -> &str {
    if status == "person" { "needs a person" } else { status }
}

/// A field of a JSON object as text, "" when it is not there.
fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

fn int(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or_default()
}

#[cfg(test)]
#[path = "orders_tests.rs"]
mod tests;
