//! The settings, this computer's health, the memory and the blueprint.

use super::{App, Body, Refusal, Reply, answer};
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
    answer(app, |app| Ok(app.factory.guard.status())).await
}

async fn blueprint(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| Ok(app.factory.blueprint.raw.clone())).await
}

async fn get_settings(State(app): State<Arc<App>>) -> Reply<Json<Value>> {
    answer(app, |app| Ok(settings_view(&app.factory.engine.settings()))).await
}

async fn put_settings(State(app): State<Arc<App>>, Body(body): Body<false>) -> Reply<Json<Value>> {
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

/// The settings after a partial body is merged into `current`. Shared by the factory's and an order's settings. 422 with a plain
/// sentence for the first thing that is wrong.
pub fn merged_settings(current: &Settings, body: &Map<String, Value>) -> Reply<Settings> {
    let mut doc = match current.to_value() {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    for (key, value) in body {
        if doc.contains_key(key) {
            doc.insert(key.clone(), value.clone());   // maker, checker and council are replaced whole when given
        }
    }
    check_settings(&doc)?;
    let pool = int_field(&doc, "pool_size")?;
    let approaches = int_field(&doc, "approaches")?;
    let max_tries = int_field(&doc, "max_tries")?;
    let cap = float_field(&doc, "cap_usd")?;
    let order_cap = float_field(&doc, "order_cap_usd")?;
    if approaches < 1 || max_tries < 1 || !(cap > 0.0 && cap < f64::INFINITY) {
        return Err(Refusal::new(422, "Loops, approaches and max tries must be 1 or more, and the spend cap above zero."));
    }
    let total = memory_field(&doc, "memory_limit_gb")?;
    let agent = memory_field(&doc, "agent_memory_gb")?;
    if total > 0.0 && agent > total {
        return Err(Refusal::new(422, "The memory of one agent can't be more than the memory of all agents together."));
    }
    if !field(&doc, "approaches_in_turn").is_boolean() {
        return Err(Refusal::new(422, "Say whether approaches are made one after another (true or false)."));
    }
    doc.insert("pool_size".into(), json!(pool));
    doc.insert("approaches".into(), json!(approaches));
    doc.insert("max_tries".into(), json!(max_tries));
    doc.insert("cap_usd".into(), json!(cap));
    doc.insert("order_cap_usd".into(), json!(order_cap));
    Ok(Settings::from_value(&Value::Object(doc)))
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

fn unreadable(key: &str, want: &str) -> Refusal {
    Refusal::new(422, format!("The settings could not be read: {key} must be {want}."))
}

fn int_field(doc: &Map<String, Value>, key: &str) -> Reply<i64> {
    py_int(field(doc, key)).ok_or_else(|| unreadable(key, "a whole number"))
}

fn float_field(doc: &Map<String, Value>, key: &str) -> Reply<f64> {
    py_float(field(doc, key)).ok_or_else(|| unreadable(key, "a number"))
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
