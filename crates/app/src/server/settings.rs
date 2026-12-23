//! The settings, this computer's health, the memory and the blueprint.

use super::{App, PlainBody, Refusal, Reply, answer};
use axum::Json;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::Router;
use factory_core::contracts::{SANDBOX_MODES, Settings};
use factory_core::presets::settings_preset;
use factory_core::py;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Arc;

const SETTINGS_NOTE: &str = "The new settings apply to orders placed from now on. Running orders keep the settings they were \
                             placed with. The number of loops changes now.";
const AGENT_TYPES: [&str; 3] = ["dryrun", "claude-code", "command"];
const FOUNDRIES: [&str; 3] = ["dryrun", "local-precheck", "manual"];
const POOL_MIN: i64 = 1;
const POOL_MAX: i64 = 32;
const TURNS_SAY: &str = "Say whether approaches are made one after another (true or false).";
const MEMORY_SAY: &str = "The memory limits must be 0 (worked out from this computer) or at least 0.5 GB.";

/// GET /api/health, /api/memory, /api/blueprint, /api/settings; PUT /api/settings; POST /api/settings/preset/{mode}
pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/memory", get(memory))
        .route("/api/blueprint", get(blueprint))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/settings/preset/{mode}", post(apply_preset))
}

async fn health(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| {
        let mut health = app.factory.machine.health();
        if let Some(map) = health.as_object_mut() {
            map.insert("ok".into(), json!(true));
        }
        Ok(health)
    })
    .await
}

async fn memory(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| {
        let mut status = app.factory.guard.status();
        if let Some(map) = status.as_object_mut() {
            let space = app.pool.disk.space();
            let free = space.free.map(|bytes| (bytes as f64 / f64::from(1 << 30) * 10.0).round() / 10.0);
            map.insert("disk_free_gb".into(), json!(free));
            map.insert("disk_low".into(), json!(space.low));
        }
        Ok(status)
    })
    .await
}

async fn blueprint(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| Ok(app.factory.blueprint.raw.clone())).await
}

async fn get_settings(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| Ok(settings_view(&app.factory.engine.settings()))).await
}

async fn put_settings(State(app): State<Arc<App>>, PlainBody(body): PlainBody) -> Reply<Json<Value>> {
    answer(app, move |app| {
        let new = merged_settings(&app.factory.engine.settings(), &body)?;
        app.factory.engine.update_settings(&new)?;
        app.factory.set_limits();
        app.pool.resize(new.pool_size);
        Ok(with_note(settings_view(&new), SETTINGS_NOTE))
    })
    .await
}

async fn apply_preset(State(app): State<Arc<App>>, Path(mode): Path<String>) -> Reply<Json<Value>> {
    answer(app, move |app| {
        let new = settings_preset(&mode).ok_or_else(|| {
            Refusal::new(404, format!("There is no settings preset named {mode}. Use dryrun or live."))
        })?;
        app.factory.engine.update_settings(&new)?;
        app.factory.set_limits();
        app.pool.resize(new.pool_size);
        Ok(with_note(settings_view(&new), SETTINGS_NOTE))
    })
    .await
}

/// How a setting that a body gives is read: a number, a whole number, true or false, text, a list of text, a list of seats, or
/// an agent. Every setting of `Settings` is here, so a body can never change one that it did not clearly say.
#[derive(Clone, Copy)]
enum Kind {
    Number,
    Whole,
    Flag,
    /// approaches_in_turn: its own sentence
    Turns,
    /// a memory limit: its own sentence
    Memory,
    Words,
    Texts,
    Seats,
    Agent,
}

const KINDS: [(&str, Kind); 23] = [
    ("pool_size", Kind::Whole),
    ("approaches", Kind::Whole),
    ("max_tries", Kind::Whole),
    ("cap_usd", Kind::Number),
    ("lease_ttl_s", Kind::Number),
    ("heartbeat_s", Kind::Number),
    ("agent_timeout_s", Kind::Number),
    ("test_timeout_s", Kind::Number),
    ("autostart", Kind::Flag),
    ("maker", Kind::Agent),
    ("checker", Kind::Agent),
    ("council", Kind::Seats),
    ("foundry", Kind::Words),
    ("dryrun_speed", Kind::Number),
    ("dryrun_seed", Kind::Whole),
    ("dryrun_request_rate", Kind::Number),
    ("dryrun_cost_usd", Kind::Number),
    ("sandbox", Kind::Words),
    ("sandbox_domains", Kind::Texts),
    ("order_cap_usd", Kind::Number),
    ("approaches_in_turn", Kind::Turns),
    ("memory_limit_gb", Kind::Memory),
    ("agent_memory_gb", Kind::Memory),
];

/// The settings after a partial body is merged into `current`. Shared by the factory's and an order's settings. 422 with a plain
/// sentence for the first thing that is wrong: a value that cannot be read is refused, never replaced by a default.
pub fn merged_settings(current: &Settings, body: &Map<String, Value>) -> Reply<Settings> {
    let mut doc = match current.to_value() {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    for (key, value) in body {
        if doc.contains_key(key) {
            doc.insert(key.clone(), value.clone());
        }
    }
    check_settings(&doc)?;
    for (key, _) in body {
        if let Some((_, kind)) = KINDS.iter().find(|(name, _)| name == key) {
            read_setting(&mut doc, key, *kind)?;
        }
    }
    let approaches = field(&doc, "approaches").as_i64().unwrap_or(0);
    let max_tries = field(&doc, "max_tries").as_i64().unwrap_or(0);
    let cap = field(&doc, "cap_usd").as_f64().unwrap_or(0.0);
    if approaches < 1 || max_tries < 1 || !(cap > 0.0 && cap < f64::INFINITY) {
        return Err(Refusal::new(422, "Loops, approaches and max tries must be 1 or more, and the spend cap above zero."));
    }
    let total = memory_field(&doc, "memory_limit_gb")?;
    let agent = memory_field(&doc, "agent_memory_gb")?;
    if total > 0.0 && agent > total {
        return Err(Refusal::new(422, "The memory of one agent can't be more than the memory of all agents together."));
    }
    if !field(&doc, "approaches_in_turn").is_boolean() {
        return Err(Refusal::new(422, TURNS_SAY));
    }
    let read = Settings::from_value(&Value::Object(doc.clone()));
    confirm_read(body, &doc, &read)?;
    Ok(read)
}

/// Reads one setting that a body gives into the document, in the form it is stored in, or refuses it with a sentence that
/// names the key.
fn read_setting(doc: &mut Map<String, Value>, key: &str, kind: Kind) -> Reply<()> {
    let value = field(doc, key).clone();
    let read = match kind {
        Kind::Number => match number_of(&value) {
            Some(n) => json!(n),
            None => return Err(refuse(key, "a number.")),
        },
        Kind::Memory => match number_of(&value).filter(|gb| *gb == 0.0 || *gb >= 0.5) {
            Some(gb) => json!(gb),
            None => return Err(Refusal::new(422, MEMORY_SAY)),
        },
        Kind::Turns => match value.as_bool() {
            Some(flag) => json!(flag),
            None => return Err(Refusal::new(422, TURNS_SAY)),
        },
        Kind::Whole => match whole_of(&value) {
            Some(n) => json!(n),
            None => return Err(refuse(key, "a whole number.")),
        },
        Kind::Flag => match value.as_bool() {
            Some(flag) => json!(flag),
            None => return Err(refuse(key, "true or false.")),
        },
        Kind::Words => match value.as_str() {
            Some(text) => json!(text),
            None => return Err(refuse(key, "text.")),
        },
        Kind::Texts => match value.as_array() {
            Some(items) if items.iter().all(Value::is_string) => value,
            _ => return Err(refuse(key, "a list of text.")),
        },
        Kind::Seats => {
            let Some(seats) = value.as_array() else { return Err(refuse(key, "a list of seats.")) };
            for seat in seats {
                let Some(cfg) = seat.as_object() else { return Err(refuse(key, "a list of seats.")) };
                check_agent_fields(cfg, key)?;
            }
            return Ok(());
        }
        Kind::Agent => {
            let Some(cfg) = value.as_object() else { return Err(refuse(key, "an agent: an object with a type.")) };
            check_agent_fields(cfg, key)?;
            return Ok(());
        }
    };
    doc.insert(key.to_string(), read);
    Ok(())
}

/// The fields of an agent that a body gives must hold what they take. A field the body leaves out keeps its default.
fn check_agent_fields(cfg: &Map<String, Value>, path: &str) -> Reply<()> {
    let text_or_nothing = |key: &str| cfg.get(key).is_none_or(|v| v.is_null() || v.is_string());
    if !text_or_nothing("model") {
        return Err(refuse(&format!("{path}.model"), "text or nothing."));
    }
    if cfg.get("family").is_some_and(|v| !v.is_string()) {
        return Err(refuse(&format!("{path}.family"), "text."));
    }
    if !text_or_nothing("effort") {
        return Err(refuse(&format!("{path}.effort"), "text or nothing."));
    }
    let command_ok = cfg.get("command").is_none_or(|v| {
        v.is_null() || v.as_array().is_some_and(|items| items.iter().all(Value::is_string))
    });
    if !command_ok {
        return Err(refuse(&format!("{path}.command"), "a list of text or nothing."));
    }
    Ok(())
}

/// The read settings must hold each given key as the body said it. A key that is not a plain value (an agent, a list of
/// seats) is checked by its own reading above.
fn confirm_read(body: &Map<String, Value>, doc: &Map<String, Value>, read: &Settings) -> Reply<()> {
    let back = read.to_value();
    for key in body.keys() {
        let plain = KINDS.iter().any(|(name, kind)| name == key && !matches!(kind, Kind::Agent | Kind::Seats));
        if plain && back.get(key) != doc.get(key) {
            return Err(refuse(key, "a value the factory can read."));
        }
    }
    Ok(())
}

/// A number from JSON or from text that holds one (Python's float() took "5" too). Not a flag, and not infinity.
fn number_of(value: &Value) -> Option<f64> {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    n.filter(|f| f.is_finite())
}

/// A whole number from JSON or from text (Python's int() took "3" and 2.7 as 2). Not a flag.
fn whole_of(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(_) => None,
        other => py_int(other),
    }
}

fn refuse(key: &str, takes: &str) -> Refusal {
    Refusal::new(422, format!("{key} must be {takes}"))
}

/// The settings with `p5_ok` and `council_families` added.
pub fn settings_view(settings: &Settings) -> Value {
    let mut view = settings.to_value();
    let families: HashSet<&str> = settings.council.iter().map(|c| c.family.as_str()).collect();
    if let Some(map) = view.as_object_mut() {
        map.insert("p5_ok".into(), json!(settings.p5_ok()));
        // rule P5 for the council: how many model families its seats come from (one family is a warning with more seats)
        map.insert("council_families".into(), json!(families.len()));
    }
    view
}

/// The note that goes with a changed settings answer.
pub(crate) fn with_note(mut view: Value, note: &str) -> Value {
    if let Some(map) = view.as_object_mut() {
        map.insert("note".into(), json!(note));
    }
    view
}

/// The settings a body may give, checked the way the dashboard's form needs: each refusal is a 422 with one plain sentence.
fn check_settings(raw: &Map<String, Value>) -> Reply<()> {
    check_agent("The maker", field(raw, "maker"))?;
    check_agent("The checker", field(raw, "checker"))?;
    match field(raw, "council") {
        Value::Array(members) => {
            for member in members {
                check_agent("A council member", member)?;
            }
        }
        other if py::truthy(other) => check_agent("A council member", &Value::Null)?,
        _ => {}
    }
    let foundry = field(raw, "foundry");
    if !foundry.as_str().is_some_and(|f| FOUNDRIES.contains(&f)) {
        let shown = py::str_of(foundry);
        let names = FOUNDRIES.join(", ");
        return Err(Refusal::new(422, format!("The foundry {shown} is not known. The foundries are: {names}.")));
    }
    let sandbox = field(raw, "sandbox");
    if !sandbox.as_str().is_some_and(|s| SANDBOX_MODES.contains(&s)) {
        let shown = py::str_of(sandbox);
        let names = SANDBOX_MODES.join(", ");
        return Err(Refusal::new(422, format!("The sandbox mode {shown} is not known. The sandbox modes are: {names}.")));
    }
    let loops = py_int(field(raw, "pool_size"));
    if !loops.is_some_and(|n| (POOL_MIN..=POOL_MAX).contains(&n)) {
        return Err(Refusal::new(422, format!("The number of loops must be from {POOL_MIN} to {POOL_MAX}.")));
    }
    let limit = py_float(field(raw, "order_cap_usd")).unwrap_or(-1.0);
    if !limit.is_finite() || limit < 0.0 {
        return Err(Refusal::new(422, "The AI spend limit per order must be a number, 0 or more."));
    }
    Ok(())
}

/// One agent's type must be one of AGENT_TYPES. A part that is not an object has no type.
fn check_agent(label: &str, config: &Value) -> Reply<()> {
    let kind = config.as_object().and_then(|c| c.get("type"));
    if kind.and_then(Value::as_str).is_some_and(|k| AGENT_TYPES.contains(&k)) {
        return Ok(());
    }
    let shown = kind.map_or_else(|| "None".to_string(), py::str_of);
    let names = AGENT_TYPES.join(", ");
    Err(Refusal::new(422, format!("{label} uses an agent type that is not known: {shown}. The agent types are: {names}.")))
}

/// A key's value, or null when the document has none.
fn field<'a>(doc: &'a Map<String, Value>, key: &str) -> &'a Value {
    doc.get(key).unwrap_or(&Value::Null)
}

/// Python's int() of a value read from JSON: None when int() would raise.
fn py_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Python's float() of a value read from JSON: None when float() would raise.
fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// A memory limit in GB: 0 (worked out from this computer) or at least 0.5.
fn memory_field(doc: &Map<String, Value>, key: &str) -> Reply<f64> {
    py_float(field(doc, key))
        .filter(|gb| gb.is_finite() && (*gb == 0.0 || *gb >= 0.5))
        .ok_or_else(|| Refusal::new(422, MEMORY_SAY))
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
