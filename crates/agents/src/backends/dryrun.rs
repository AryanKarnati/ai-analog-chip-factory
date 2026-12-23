//! The simulated agent: no model is called. It is free and gives the same result for the same order, task and try.
//!
//! Every random choice comes from a `Random` built from the seed, the order, the task, the role, the try, the approach
//! and the council step/seat, so the same inputs always give the same answer. It draws its numbers in the same order as
//! the Python factory (factory/backends/dryrun.py), so the two give the same answers and the same files.

use factory_core::contracts::{AgentBackend, AgentCall, AgentConfig, AgentResult, COUNCIL_CAP_OPTIONS, Settings};
use factory_core::py;
use factory_core::pyrandom::Random;
use factory_core::util::blueprint_json;
use factory_core::{Error, Result};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const SLICES: usize = 4;
const DEFAULT_OPTIONS: [&str; 2] = ["keep the leading option", "switch to the runner-up"];
const LOWER_SHARE: f64 = 0.4; // a lower-rung estimate is drawn within this share of the earlier value
const PROMPT_COUNT: usize = 20; // the sealed prompts a dry-run maker writes
const CAP_WEIGHTS: [f64; 4] = [0.55, 0.25, 0.15, 0.05];
const CANCELLED: &str = "cancelled: the lease was lost";

const TOOL_TEMPLATE: &str = r##""""Dry-run tool (written by the dry run): prints one JSON object."""
import json
import sys

NAME = __NAME__


def main():
    if "--help" in sys.argv:
        print(json.dumps({"tool": NAME, "usage": "python <file> [--help] [--selftest]"}))
        return 0
    if "--selftest" in sys.argv:
        print(json.dumps({"tool": NAME, "selftest": "passed"}))
        return 0
    print(json.dumps({"ok": True, "dryrun": True}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
"##;

const TEST_TEMPLATE: &str = r##""""Dry-run check (written by the dry-run checker): the number dryrun_ok must be 1."""
__CANARY_LINE__
import json
import os
import sys

TASK = __TASK__
TRY = __TRY__
RUN = __RUN__        # a result made before this run no longer holds (0: any result will do)


def main():
    path = os.environ.get("FACTORY_RESULT", "result.json")
    with open(path, encoding="utf-8") as f:
        result = json.load(f)
    value = None
    for number in result.get("numbers", []) or []:
        if isinstance(number, dict) and number.get("name") == "dryrun_ok":
            value = number.get("value")
            break
    run = 0
    if RUN:
        with open(os.path.join(os.environ.get("FACTORY_OUTPUTS", "outputs"), "dryrun.json"), encoding="utf-8") as f:
            run = json.load(f).get("run", 0)
    passed = value == 1 and run >= RUN
    case = "" if passed else "dryrun_ok was " + str(value) + " on try " + str(TRY)
    if value == 1 and not passed:
        case = "The dry run says that the earlier result does not hold on the moved inputs."
    print(json.dumps({"pass": passed, "metrics": {"dryrun_ok": value}, "case": case}))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
"##;

pub struct DryRunBackend {
    cfg: AgentConfig,
    settings: Settings,
    sim: Value,
}

impl DryRunBackend {
    /// sim None: the blueprint's own `sim` part. An unreadable blueprint is an error here, when the backend is made.
    pub fn try_new(cfg: &AgentConfig, settings: &Settings, sim: Option<Value>) -> Result<DryRunBackend> {
        let sim = match sim {
            Some(sim) => sim,
            None => blueprint_sim()?,
        };
        Ok(DryRunBackend {
            cfg: cfg.clone(),
            settings: settings.clone(),
            sim,
        })
    }

    /// `try_new`, for the callers that cannot fail: with an unreadable blueprint every maker and checker call says so.
    pub fn new(cfg: &AgentConfig, settings: &Settings, sim: Option<Value>) -> DryRunBackend {
        Self::try_new(cfg, settings, sim).unwrap_or_else(|_| DryRunBackend {
            cfg: cfg.clone(),
            settings: settings.clone(),
            sim: Value::Null,
        })
    }

    fn rng(&self, call: &AgentCall) -> Random {
        let m = &call.meta;
        let mut key = [
            self.settings.dryrun_seed.to_string(),
            call.order_id.clone(),
            call.task_id.clone(),
            call.role.clone(),
            py::str_of(&get_or(m, "try", json!(1))),
            py::str_of(&get_or(m, "approach", json!(0))),
            py::str_of(&get_or(m, "council_step", json!(""))),
            py::str_of(&get_or(m, "seat", json!(""))),
        ]
        .join("|");
        for part in ["round", "run"] {
            // each council round and each rerun draws afresh
            if let Some(value) = m.get(part).filter(|v| py::truthy(v)) {
                key += &format!("|{part}{}", py::str_of(value));
            }
        }
        Random::from_text(&key)
    }

    fn dispatch(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> Result<AgentResult> {
        match call.role.as_str() {
            "maker" | "checker" if self.sim.is_null() => Ok(failed("dryrun error: the blueprint's sim part could not be read")),
            "maker" => self.maker(call, on_event),
            "checker" => self.checker(call),
            "redteam" => Ok(AgentResult {
                ok: true,
                data: Some(json!({"pass": true, "findings": [], "case": ""})),
                text: "dry run: passed".into(),
                ..Default::default()
            }),
            "council" => self.council(call),
            other => Ok(failed(format!("dryrun backend has no role {}", py::repr_str(other)))),
        }
    }

    fn write_transcript(&self, call: &AgentCall, result: &AgentResult) -> Result<()> {
        let try_n = get_or(&call.meta, "try", json!(1));
        let mut head = format!("dry run: {} for {}, try {}", call.role, call.task_id, py::str_of(&try_n));
        if let Some(approach) = call.meta.get("approach") {
            head += &format!(", approach {}", py::str_of(approach));
        }
        let mut lines = vec![head];
        if result.ok {
            lines.push("result: ok".into());
        } else {
            let error = result.error.as_deref().filter(|e| !e.is_empty()).unwrap_or("no answer");
            lines.push(format!("result: failed: {error}"));
        }
        if let (true, "maker", Some(data)) = (result.ok, call.role.as_str(), result.data.as_ref().and_then(Value::as_object)) {
            let numbers: &[Value] = data.get("numbers").and_then(Value::as_array).map_or(&[], Vec::as_slice);
            let pages: BTreeSet<String> = numbers
                .iter()
                .filter_map(Value::as_object)
                .map(|n| match n.get("page") {
                    Some(page) if py::truthy(page) => py::str_of(page),
                    _ => "orders".into(),
                })
                .collect();
            let shown = if pages.is_empty() {
                "no page".to_string()
            } else {
                pages.into_iter().collect::<Vec<_>>().join(", ")
            };
            lines.push(format!("posted numbers to: {shown}"));
        }
        lines.push(format!("cost: {:.2} usd (simulated)", result.cost_usd));
        put(call.workdir.join("transcript.txt"), lines.join("\n") + "\n")?;
        Ok(())
    }

    // ------------------------------------------------------------------ maker

    fn maker(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> Result<AgentResult> {
        let m = &call.meta;
        let mut rng = self.rng(call);
        let kind = py::str_of(&get_or(m, "kind", json!("make")));
        let try_n = get_or(m, "try", json!(1));
        let approach = get_or(m, "approach", json!(0));
        let rung = match m.get("rung") {
            Some(rung) if py::truthy(rung) => rung.clone(),
            _ => json!("guess"),
        };
        let sim = &self.sim;

        // sleep: blueprint duration, jittered, scaled to dry-run wall time
        let durations = lookup(sim, "duration")?;
        let duration = num(match durations.get(&kind) {
            Some(value) => value,
            None => lookup(durations, "make")?,
        })?;
        let jitter = match sim.get("jitter") {
            Some(value) => num(value)?,
            None => 0.0,
        };
        let total = duration * (1.0 + jitter * (2.0 * rng.random() - 1.0)) * self.settings.dryrun_speed;
        for i in 0..SLICES {
            if pause(call, total.max(0.0) / SLICES as f64) {
                return Ok(failed(CANCELLED));
            }
            if let Some(on_event) = on_event {
                on_event(&format!("working {}%", 100 * (i + 1) / SLICES));
            }
        }

        // fail: only while try < maxTries, so the last try always passes
        let max_tries = match sim.get("maxTries") {
            Some(value) => num(value)?,
            None => self.settings.max_tries as f64,
        };
        let fail = if num(&try_n)? < max_tries {
            let rate = match lookup(sim, "fail")?.get(&kind) {
                Some(value) => num(value)?,
                None => 0.0,
            };
            rng.random() < rate
        } else {
            false
        };

        // outputs
        let outputs = call.workdir.join("outputs");
        make_dir(&outputs)?;
        let mut made = Map::new();
        made.insert("ok".into(), json!(!fail));
        made.insert("task".into(), json!(call.task_id));
        made.insert("try".into(), try_n.clone());
        made.insert("approach".into(), approach.clone());
        if let Some(run) = m.get("run").filter(|v| py::truthy(v)) {
            made.insert("run".into(), run.clone()); // a rerun: which one
        }
        put(
            outputs.join("dryrun.json"),
            py::dumps_pretty(&Value::Object(made), false, true),
        )?;

        let estimate = py::round_to(rng.uniform(0.5, 2.0), 4);
        let page = number_page(m.get("writes"));

        // tools this task must build (a missing tool): one tiny script each, listed only on an ok answer
        let mut tools = Vec::new();
        for name in list_of(m.get("missing_tools")) {
            let file = format!("outputs/{}", file_name(&name));
            write_tool(call, &file, &name)?;
            if !fail {
                let description = format!("Dry-run {} tool.", py::str_of(&name));
                tools.push(json!({"name": name, "file": file, "description": description}));
            }
        }

        // sealed prompts: the same twenty on every try, so the split is the same too
        let mut seal = None;
        if m.get("seal").is_some_and(py::truthy) {
            let prompts: Vec<String> = (1..=PROMPT_COUNT)
                .map(|i| {
                    format!(
                        "Dry-run item {i:02} for {}: the result must match the reference for this step.",
                        call.task_id
                    )
                })
                .collect();
            put(
                outputs.join("prompts.json"),
                py::dumps_pretty(&json!(prompts), false, true) + "\n",
            )?;
            seal = Some(json!([{"file": "outputs/prompts.json", "hidden_share": 0.5}]));
        }

        let mut numbers: Vec<Value> = match &page {
            Some(page) => vec![
                json!({"name": "dryrun_ok", "value": if fail { 0 } else { 1 }, "page": page}),
                json!({"name": "estimate", "value": estimate, "unit": "a.u.", "rung": rung, "page": page}),
            ],
            None => Vec::new(),
        };
        let mut library = Vec::new();
        let is_lab = kind == "lab";
        if is_lab {
            library.push(json!({
                "name": format!("{}-block", call.task_id),
                "description": "Dry-run block",
                "files": ["outputs/dryrun.json"],
            }));
        }

        let mut requests = Vec::new();
        if !is_lab && rng.random() < self.settings.dryrun_request_rate {
            requests.push(json!({
                "kind": "block",
                "title": format!("Dry-run block for {}", call.task_id),
                "detail": "A block the dry run pretends is missing.",
            }));
        }

        let mut decision_needed = Value::Null;
        if let Some(rule) = m.get("council_rule").filter(|v| py::truthy(v))
            && try_n.as_f64() == Some(1.0)
            && approach.as_f64() == Some(0.0)
            && !m.get("decision").is_some_and(py::truthy)
            && rng.random() < 0.25
        {
            decision_needed = json!({"question": rule, "options": DEFAULT_OPTIONS});
        }

        // an estimate that measures an earlier one again: drawn near that value
        let lower = list_of(m.get("lower"));
        if let (Some(first), Some(_), Some(value)) = (
            lower.first().and_then(Value::as_object),
            page.as_ref(),
            lower.first().and_then(|f| f.get("value")).and_then(number_like),
        ) {
            let drawn = py::round_to(value * rng.uniform(1.0 - LOWER_SHARE, 1.0 + LOWER_SHARE), 4);
            let checks = first.get("key").cloned().unwrap_or(Value::Null);
            for number in numbers.iter_mut() {
                if number.get("name") == Some(&json!("estimate"))
                    && let Some(fields) = number.as_object_mut()
                {
                    fields.insert("value".into(), json!(drawn));
                    fields.insert("checks".into(), checks.clone());
                }
            }
        }

        let outcome = if fail {
            "the made output failed its check on purpose."
        } else {
            "made a placeholder output that passes."
        };
        let summary = format!("Dry run of {} on try {}: {outcome}", call.task_id, py::str_of(&try_n));
        let mut data = json!({
            "summary": summary,
            "numbers": numbers,
            "artifacts": ["outputs/dryrun.json"],
            "library": library,
            "requests": requests,
            "tools": tools,
            "journal": [],
            "decision_needed": decision_needed,
        });
        if let Some(seal) = seal {
            data["seal"] = seal;
        }
        Ok(AgentResult {
            ok: true,
            data: Some(data),
            text: summary,
            cost_usd: 0.0,
            ..Default::default()
        })
    }

    // ------------------------------------------------------------------ checker

    fn checker(&self, call: &AgentCall) -> Result<AgentResult> {
        let m = &call.meta;
        let open_dir = call.workdir.join("tests").join("open");
        let hidden_dir = call.workdir.join("tests").join("hidden");
        make_dir(&open_dir)?;
        make_dir(&hidden_dir)?;
        let try_n = get_or(m, "try", json!(1));
        // on a rerun the blueprint's sim keeps a share of the work: that often, the earlier result still holds
        let mut run = get_or(m, "run", json!(0));
        if py::truthy(&run) {
            let stale_keep = match self.sim.get("staleKeep") {
                Some(value) => num(value)?,
                None => 0.5,
            };
            if self.rng(call).random() < stale_keep {
                run = json!(0);
            }
        }
        let canary = m.get("canary").filter(|v| py::truthy(v)).map(py::str_of).unwrap_or_default();
        let open_text = test_file(&call.task_id, &try_n, None, &run)?;
        let hidden_text = test_file(&call.task_id, &try_n, Some(&canary), &run)?;
        let open_path = open_dir.join("test_open.py");
        let hidden_path = hidden_dir.join("test_hidden.py");
        let same = is_same_text(&open_path, &open_text) && is_same_text(&hidden_path, &hidden_text);
        put(&open_path, open_text)?;
        put(&hidden_path, hidden_text)?;

        let mut data = Map::new();
        data.insert(
            "open_description".into(),
            json!("Checks that the dry-run number dryrun_ok is 1."),
        );
        data.insert(
            "hidden_description".into(),
            json!("Checks the same number again, with a sealed part."),
        );
        if same {
            data.insert(
                "unchanged_because".into(),
                json!("The dry run checks one number, whatever was decided."),
            );
        }
        let mut rulers = Vec::new();
        for name in list_of(m.get("missing_rulers")) {
            let file = format!("rulers/{}", file_name(&name));
            write_tool(call, &file, &name)?;
            let description = format!("Dry-run {} ruler.", py::str_of(&name));
            rulers.push(json!({"name": name, "file": file, "description": description}));
        }
        if !rulers.is_empty() {
            data.insert("rulers".into(), Value::Array(rulers));
        }
        Ok(AgentResult {
            ok: true,
            data: Some(Value::Object(data)),
            text: "dry run: tests written".into(),
            ..Default::default()
        })
    }

    // ------------------------------------------------------------------ council

    fn council(&self, call: &AgentCall) -> Result<AgentResult> {
        let m = &call.meta;
        let mut rng = self.rng(call);
        let step = match m.get("council_step").filter(|v| py::truthy(v)) {
            Some(step) => step.clone(),
            None => json!("answer"),
        };
        let mut options = list_of(m.get("options"));
        if options.is_empty() {
            options.push(json!("none"));
        }
        let data = match step.as_str() {
            Some("answer") => {
                let choice = council_pick(&mut rng, &options);
                let fallback = options.iter().find(|o| **o != choice).cloned().unwrap_or_else(|| json!(""));
                let argument = format!("Dry run: {} is the sensible pick.", py::str_of(&choice));
                json!({
                    "choice": choice,
                    "argument": argument,
                    "second": fallback,
                    "against": "Dry run: the other options cost more.",
                })
            }
            Some("rank") => {
                let mut labels = list_of(m.get("labels"));
                rng.shuffle(&mut labels);
                json!({"ranking": labels})
            }
            Some("vote") => json!({"choice": council_pick(&mut rng, &options), "reopen": []}),
            _ => return Ok(failed(format!("dryrun council has no step {}", py::repr(&step)))),
        };
        let text = py::dumps(&data);
        Ok(AgentResult {
            ok: true,
            data: Some(data),
            text,
            ..Default::default()
        })
    }
}

impl AgentBackend for DryRunBackend {
    fn name(&self) -> &str {
        "dryrun"
    }
    fn family(&self) -> &str {
        &self.cfg.family
    }
    fn run(&self, call: &AgentCall, on_event: Option<&(dyn Fn(&str) + Sync)>) -> AgentResult {
        let started = Instant::now();
        if let Err(e) = make_dir(&call.workdir) {
            return failed(format!("dryrun error: {e}"));
        }
        // a dry run should never take the loop down silently
        let mut result = match self.dispatch(call, on_event) {
            Ok(result) => result,
            Err(e) => failed(format!("dryrun error: {e}")),
        };
        result.duration_s = started.elapsed().as_secs_f64();
        result.cost_usd = self.settings.dryrun_cost_usd; // every call costs the same simulated amount
        if let Err(e) = self.write_transcript(call, &result) {
            return failed(format!("dryrun error: {e}"));
        }
        result
    }
}

// ───────────────────────── helpers ─────────────────────────

/// Writes a file; an error names the file.
fn put(path: impl AsRef<Path>, text: impl AsRef<[u8]>) -> Result<()> {
    let path = path.as_ref();
    fs::write(path, text).map_err(|e| Error::other(format!("could not write {}: {e}", path.display())))
}

/// Makes a folder (and the ones above it); an error names the folder.
fn make_dir(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    fs::create_dir_all(path).map_err(|e| Error::other(format!("could not make the folder {}: {e}", path.display())))
}

/// Reads a file; an error names the file.
fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| Error::other(format!("could not read {}: {e}", path.display())))
}

fn failed(error: impl Into<String>) -> AgentResult {
    AgentResult {
        ok: false,
        error: Some(error.into()),
        ..Default::default()
    }
}

/// The blueprint's `sim` part, read fresh (the caller keeps its own copy).
fn blueprint_sim() -> Result<Value> {
    let text = read_text(&blueprint_json())?;
    let blueprint: Value = serde_json::from_str(&text)?;
    blueprint
        .get("sim")
        .cloned()
        .ok_or_else(|| Error::other("the blueprint has no sim part"))
}

fn get_or(map: &Map<String, Value>, key: &str, default: Value) -> Value {
    map.get(key).cloned().unwrap_or(default)
}

/// A list from the call (`list(x or [])`): an empty list when the part is missing or not a list.
fn list_of(value: Option<&Value>) -> Vec<Value> {
    value
        .filter(|v| py::truthy(v))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn lookup<'a>(table: &'a Value, key: &str) -> Result<&'a Value> {
    table.get(key).ok_or_else(|| Error::not_found(key))
}

fn num(value: &Value) -> Result<f64> {
    number_like(value).ok_or_else(|| Error::other(format!("{} is not a number", py::repr(value))))
}

/// A number as Python reads it: bool counts as 0 or 1.
fn number_like(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        other => other.as_f64(),
    }
}

/// `int(value)` for a value read from JSON.
fn int_of(value: &Value) -> Result<i64> {
    match value {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or_else(|| Error::other(format!("int() cannot read {}", py::repr(value)))),
        Value::String(s) => s
            .trim()
            .parse()
            .map_err(|_| Error::other(format!("invalid literal for int(): {}", py::repr(value)))),
        _ => Err(Error::other(format!("int() cannot read {}", py::repr(value)))),
    }
}

/// Where the dry run posts its numbers: orders if the task writes it, else the first writable page.
///
/// No "writes" key at all (a direct call without a task) keeps the old behaviour: orders. An explicit empty list means
/// the task may write no page, so no numbers.
fn number_page(writes: Option<&Value>) -> Option<String> {
    match writes {
        None | Some(Value::Null) => Some("orders".into()),
        Some(Value::Array(items)) => {
            let pages: Vec<String> = items.iter().map(py::str_of).collect();
            if pages.iter().any(|p| p == "orders") {
                Some("orders".into())
            } else {
                pages.first().cloned()
            }
        }
        Some(_) => None,
    }
}

fn pause(call: &AgentCall, seconds: f64) -> bool {
    let seconds = seconds.max(0.0);
    match &call.cancel {
        Some(cancel) => cancel.wait(seconds),
        None => {
            thread::sleep(Duration::try_from_secs_f64(seconds).unwrap_or_default());
            false
        }
    }
}

/// A dry-run seat's pick. At the spend cap it leans like a sensible person: mostly more budget, sometimes another
/// approach or the fallback, rarely parking the order. Other questions: any option, evenly.
fn council_pick(rng: &mut Random, options: &[Value]) -> Value {
    let at_cap =
        options.len() == COUNCIL_CAP_OPTIONS.len() && options.iter().zip(COUNCIL_CAP_OPTIONS).all(|(o, c)| o.as_str() == Some(c));
    if at_cap {
        json!(*rng.weighted(&COUNCIL_CAP_OPTIONS, &CAP_WEIGHTS))
    } else {
        rng.choice(options).clone()
    }
}

fn file_name(name: &Value) -> String {
    py::str_of(name).replace('-', "_") + ".py"
}

/// A tiny script that answers --help, --selftest and prints one JSON object.
fn tool_file(name: &Value) -> String {
    TOOL_TEMPLATE.replace("__NAME__", &py::dumps(name))
}

fn write_tool(call: &AgentCall, file: &str, name: &Value) -> Result<()> {
    let path = call.workdir.join(file);
    if let Some(parent) = path.parent() {
        make_dir(parent)?;
    }
    put(path, tool_file(name))?;
    Ok(())
}

fn test_file(task_id: &str, try_n: &Value, canary: Option<&str>, run: &Value) -> Result<String> {
    let text = TEST_TEMPLATE
        .replace("__TASK__", &py::dumps(&Value::String(task_id.into())))
        .replace("__TRY__", &py::dumps(try_n))
        .replace("__RUN__", &int_of(run)?.to_string());
    let line = canary.map_or_else(String::new, |c| format!("# canary: {}", c.replace('\n', " ")));
    Ok(text.replace("__CANARY_LINE__", &line))
}

fn is_same_text(path: &Path, text: &str) -> bool {
    path.is_file() && fs::read_to_string(path).is_ok_and(|old| old == text)
}

#[cfg(test)]
#[path = "dryrun_tests.rs"]
mod tests;
