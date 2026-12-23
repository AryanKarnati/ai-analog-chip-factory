//! Order presets, the order form (DESIGN.md §8.2.1) and the two settings presets (dryrun, live).

use crate::contracts::{LIVE_PRESET, Settings};
use crate::py;
use crate::{Error, Result};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The blueprint's factory: 10 maker loops, and several unlike approaches at once. "Several" is read as 3, the least.
pub const BLUEPRINT_LOOPS: i64 = 10;
pub const BLUEPRINT_APPROACHES: i64 = 3;
const FEWER_NOTE: &str = concat!(
    "The blueprint's factory runs 10 loops with several approaches at once. ",
    "Fewer cost less and take longer. ",
    "Change this in Settings."
);
/// The order in which a form gives up what it cannot have (the checkbox "give up first": all of them).
const GIVE_UP_ORDER: [&str; 4] = ["users per chip", "tokens/J", "context length", "tokens/s"];

/// The blueprint's own example order (preset "order1").
pub fn order1() -> Value {
    json!({
        "name": "Order 1 — Llama 3.1 8B",
        "preset": "order1",
        "model": "meta-llama/Llama-3.1-8B",
        "decoding": "greedy",
        "targets": {
            "tokens_per_s": 20000,
            "context_len": 131072,
            "users_per_chip": 1,
            "tokens_per_j": null,
            "accuracy_floor": 0.99
        },
        "budget_usd": null,
        "process_candidates": [],
        "adapters_allowed": false,
        "give_up_first": [
            "users per chip",
            "tokens/J",
            "context length",
            "tokens/s"
        ],
        "notes": ""
    })
}
/// The small first order (preset "pilot").
pub fn pilot() -> Value {
    json!({
        "name": "Pilot — tiny model on IHP SG13G2",
        "preset": "pilot",
        "model": "roneneldan/TinyStories-1M",
        "decoding": "greedy",
        "targets": {
            "tokens_per_s": 1000,
            "context_len": 256,
            "users_per_chip": 1,
            "tokens_per_j": null,
            "accuracy_floor": 0.99
        },
        "budget_usd": null,
        "process_candidates": [
            "IHP SG13G2 (open PDK)"
        ],
        "adapters_allowed": false,
        "give_up_first": [
            "tokens/s",
            "context length"
        ],
        "notes": ""
    })
}
/// {"order1": …, "pilot": …}
pub fn presets() -> Value {
    json!({"order1": order1(), "pilot": pilot()})
}
/// The settings of "dryrun" or "live"; None for another name.
pub fn settings_preset(mode: &str) -> Option<Settings> {
    match mode {
        "dryrun" => Some(Settings::default()),
        "live" => {
            let mut doc = Settings::default().to_value();
            if let (Some(doc), Some(live)) = (doc.as_object_mut(), LIVE_PRESET.as_object()) {
                for (key, value) in live {
                    doc.insert(key.clone(), value.clone());
                }
            }
            Some(Settings::from_value(&doc))
        }
        _ => None,
    }
}

/// Fills a posted order form from its preset. Error::Invalid in plain words for a field that cannot be used.
pub fn order_form(body: &Value) -> Result<Value> {
    let empty = Map::new();
    let body = body.as_object().unwrap_or(&empty);
    let preset = body.get("preset").filter(|v| py::truthy(v)).cloned().unwrap_or_else(|| json!("order1"));
    let name = preset_name(&preset)?;
    let base = if name == "pilot" { pilot() } else { order1() };

    let mut form = Map::new();
    for key in ["name", "model", "decoding", "budget_usd", "adapters_allowed", "notes"] {
        form.insert(key.into(), present(body, key).cloned().unwrap_or_else(|| base[key].clone()));
    }
    form.insert("preset".into(), json!(name));
    let targets = targets_of(body, &base)?;
    form.insert("targets".into(), Value::Object(targets));
    let budget = form.get("budget_usd").cloned().unwrap_or(Value::Null);
    form.insert("budget_usd".into(), number("budget_usd", &budget, 0.0, None, false)?);
    let candidates = present(body, "process_candidates").unwrap_or(&base["process_candidates"]);
    form.insert("process_candidates".into(), json!(split_candidates(candidates)?));
    form.insert("give_up_first".into(), give_up_first(body, &base)?);
    form.insert("model_path".into(), model_path(body)?);

    let adapters = form.get("adapters_allowed").cloned().unwrap_or(Value::Null);
    form.insert("adapters_allowed".into(), json!(py::truthy(&adapters)));
    if !form.get("name").is_some_and(py::truthy) {
        form.insert("name".into(), base["name"].clone());
    }
    let notes = form.get("notes").cloned().unwrap_or(Value::Null);
    form.insert("notes".into(), if py::truthy(&notes) { notes } else { json!("") });
    Ok(Value::Object(form))
}

/// What the Start box of a live order says: the loops, the approaches, and the spend limits, in plain sentences.
pub fn start_lines(settings: &Settings) -> Vec<String> {
    let turn = if settings.approaches_in_turn && settings.approaches > 1 { ", one after another" } else { "" };
    let mut lines = vec![format!(
        "Loops working at once: {}. Approaches each try makes: {}{turn}.",
        settings.pool_size, settings.approaches
    )];
    if settings.pool_size < BLUEPRINT_LOOPS || settings.approaches < BLUEPRINT_APPROACHES {
        lines.push(FEWER_NOTE.to_string());
    }
    let limit = if settings.order_cap_usd > 0.0 {
        format!("${:.2}", settings.order_cap_usd)
    } else {
        "no limit (none is set)".to_string()
    };
    lines.push(format!("Each task run may spend ${:.2}. The whole order may spend {limit}.", settings.cap_usd));
    lines
}

/// A key of the posted form, unless it is missing or null (Python's `body.get(key) is None`).
fn present<'a>(body: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    body.get(key).filter(|v| !v.is_null())
}

/// The preset's name, or the error for a name there is no preset for.
fn preset_name(preset: &Value) -> Result<&'static str> {
    let text = match preset {
        Value::String(text) => text.as_str(),
        Value::Array(_) => return Err(Error::other("unhashable type: 'list'")),
        Value::Object(_) => return Err(Error::other("unhashable type: 'dict'")),
        other => return Err(no_preset(&py::repr(other))),
    };
    match text {
        "order1" => Ok("order1"),
        "pilot" => Ok("pilot"),
        other => Err(no_preset(&py::repr_str(other))),
    }
}

fn no_preset(shown: &str) -> Error {
    Error::invalid(format!("There is no preset named {shown}. Use order1 or pilot."))
}

/// The preset's targets, with the posted ones merged in key by key. Each number target is checked.
fn targets_of(body: &Map<String, Value>, base: &Value) -> Result<Map<String, Value>> {
    let mut targets = base["targets"].as_object().cloned().unwrap_or_default();
    if let Some(given) = body.get("targets").filter(|v| py::truthy(v)) {
        let Some(map) = given.as_object() else {
            return Err(Error::other(format!("'{}' object has no attribute 'items'", type_name(given))));
        };
        for (key, value) in map {
            targets.insert(key.clone(), value.clone());
        }
    }
    let checks: [(&str, Option<f64>, bool); 5] = [
        ("tokens_per_s", None, false),
        ("context_len", None, true),
        ("users_per_chip", None, true),
        ("tokens_per_j", None, false),
        ("accuracy_floor", Some(1.0), false),
    ];
    for (key, high, whole) in checks {
        if let Some(value) = targets.get(key).cloned() {
            let checked = number(&format!("targets.{key}"), &value, 0.0, high, whole)?;
            targets.insert(key.to_string(), checked);
        }
    }
    Ok(targets)
}

/// A number of the form, or None when it is left empty. ValueError in plain words for anything else.
fn number(name: &str, value: &Value, low: f64, high: Option<f64>, whole: bool) -> Result<Value> {
    if value.is_null() || value.as_str() == Some("") {
        return Ok(Value::Null);
    }
    let text = py::fmt_g(low);
    let number = match value {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x > low),
        _ => None,
    };
    let Some(x) = number else {
        return Err(number_error(name, whole, &text, high));
    };
    if high.is_some_and(|h| x > h) || (whole && x != x.trunc()) {
        return Err(number_error(name, whole, &text, high));
    }
    if whole && x.abs() < 9.0e18 {
        return Ok(json!(x as i64));
    }
    Ok(value.clone())
}

fn number_error(name: &str, whole: bool, low: &str, high: Option<f64>) -> Error {
    let kind = if whole { "a whole number" } else { "a number" };
    let high = high.map_or_else(String::new, |h| format!(" and at most {}", py::fmt_g(h)));
    Error::invalid(format!("{name} must be {kind} above {low}{high}."))
}

/// The dashboard sends a text box ("a, b" or one per line); the API also accepts a list.
fn split_candidates(value: &Value) -> Result<Vec<String>> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(text) => {
            let parts = text.replace('\n', ",");
            Ok(parts.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect())
        }
        other => Ok(iterate(other)?.iter().map(|v| py::str_of(v).trim().to_owned()).filter(|s| !s.is_empty()).collect()),
    }
}

/// The checkbox (true: the preset's list is kept in GIVE_UP_ORDER), a text box, or a list.
fn give_up_first(body: &Map<String, Value>, base: &Value) -> Result<Value> {
    let items: Vec<String> = match present(body, "give_up_first") {
        None => return Ok(base["give_up_first"].clone()),
        Some(Value::Bool(true)) => GIVE_UP_ORDER.iter().map(|s| s.to_string()).collect(),
        Some(Value::Bool(false)) => Vec::new(),
        Some(Value::String(text)) => text.split(',').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect(),
        Some(other) => iterate(other)?.iter().map(py::str_of).collect(),
    };
    Ok(json!(items))
}

/// The folder with the model's files, as an absolute path, or null. It must be an existing folder.
fn model_path(body: &Map<String, Value>) -> Result<Value> {
    let text = match body.get("model_path") {
        Some(Value::String(path)) => path.trim(),
        _ => "",
    };
    if text.is_empty() {
        return Ok(Value::Null);
    }
    let folder = absolute(&expand_home(text));
    if !folder.is_dir() {
        return Err(Error::invalid(format!("There is no folder at {text}.")));
    }
    Ok(json!(folder.components().collect::<PathBuf>().to_string_lossy()))
}

/// `Path(text).expanduser()`: a leading "~" is the home folder.
fn expand_home(text: &str) -> PathBuf {
    let rest = text.strip_prefix('~').filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match (rest, std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest.trim_start_matches('/')),
        _ => PathBuf::from(text),
    }
}

/// `Path.absolute()`: a relative path is taken from the current folder. Nothing is read from the disk.
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir().map_or_else(|_| path.to_path_buf(), |dir| dir.join(path))
}

/// Python's `for x in value`: a list gives its items, a dict its keys; anything else is not iterable.
fn iterate(value: &Value) -> Result<Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().map(|k| json!(k)).collect()),
        other => Err(Error::other(format!("'{}' object is not iterable", type_name(other)))),
    }
}

/// The name Python gives the type of a value read from JSON.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

#[cfg(test)]
#[path = "presets_tests.rs"]
mod tests;
