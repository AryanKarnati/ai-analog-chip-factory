//! ToolRegistry: the Tools page, ruler locks and the tools' files (DESIGN.md §7). `health` lives in Machine.

use crate::Result;
use crate::blueprint::Blueprint;
use crate::contracts::TaskDef;
use crate::py;
use crate::store::Store;
use crate::util;
use crate::Error;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Tools the agents run themselves (their own web search). Never copied, never missing, never changed (DESIGN §5.5 A).
const AGENT_TOOLS: [(&str, &str); 1] = [("search-papers", "Agents search the web themselves (WebSearch, WebFetch).")];

const TOOL_INFO: [(&str, &str); 40] = [
    ("trace-model", "Traces a neural network into its list of operations, with tensor shapes."),
    ("compare-to-reference", "Compares saved outputs with the reference's, exactly or within a tolerance."),
    ("profile-ranges", "Measures the value range of each layer's activations and names the outlier channels."),
    ("physics-budget",
        "Works out the physical limits (noise, converter energy, settling, density) and checks targets against them."),
    ("system-model", "A system model of host, chip and power that checks the targets end to end."),
    ("trace-requirements", "Checks that every requirement traces to a task and a test, and finds contradictions."),
    ("score-hidden-set", "Scores a candidate's answers on a hidden set: agreement, flips and divergence."),
    ("run-reference", "Runs the reference model from its seed so every saved number can be rerun exactly."),
    ("seal-tests", "Splits test items into open and hidden parts with a seeded draw that replays exactly."),
    ("inject-error", "Injects a modelled error (noise, rounding, defects) into the model and records the accuracy."),
    ("search-papers", "Searches published papers and reports for chip and process numbers and their sources."),
    ("read-pdk", "Summarises a process design kit: model files, check decks, layer maps and pad libraries."),
    ("size-from-tables", "Sizes a circuit from the device tables in the process kit."),
    ("draw-cell", "Draws a layout cell in GDSII from a sized circuit."),
    ("check-rules", "Runs a design-rule (DRC) deck, or the kit's own DRC runner, on a layout and counts the violations."),
    ("extract-wiring", "Pulls the wiring out of a layout: LVS against the schematic, or a netlist with its parasitics (magic)."),
    ("precheck-gds", "Prechecks a GDSII file: header, checksums, a top cell and the basic rules."),
    ("cost-model", "Adds up the cost from quotes and published ranges."),
    ("yield-model", "Estimates the die yield and the escape rate from the defect density."),
    ("fold-and-round", "Folds the model's weights and rounds them to the chip's number formats."),
    ("chip-sim", "Simulates the chip's event and token timing at block level."),
    ("sim-vs-spice", "Compares the chip simulator with SPICE on sampled sub-circuits."),
    ("check-settling", "Measures how long a node takes to settle inside a band around its final value."),
    ("spice-optimize", "Sizes and tunes a circuit by running SPICE."),
    ("fit-block-model", "Fits a fast behavioural model of a block to its SPICE or extracted results."),
    ("run-corners", "Runs an ngspice netlist over process corners and temperatures and collects the measurements."),
    ("check-em", "Checks current density against the electromigration limits."),
    ("compile-weights", "Turns the rounded weights into the geometry of the arrays."),
    ("read-back-weights", "Reads the weights back out of the compiled geometry, level by level."),
    ("build-padring", "Builds the pad ring from the process kit's pad library."),
    ("check-esd", "Checks ESD discharge paths and latch-up rules against the foundry's rules."),
    ("plan-package", "Plans the package: bond wires and the signal map from die to package."),
    ("place-chip", "Places the blocks on the floorplan and checks that each die fits one reticle."),
    ("inject-defects", "Plants random array defects in the fault simulation."),
    ("estimate-yield", "Estimates the yield behind each target, using the error bars."),
    ("finish-chip", "Adds the fill and the seal ring to the final GDSII file."),
    ("check-power-grid", "Checks supply drop, current density and heat on the power grid."),
    ("xor-layout", "XORs two layout files layer by layer and counts what differs."),
    ("submit-tapeout", "Packages the tapeout files and submits them to the foundry."),
    ("compare-checksum", "Compares the checksums the foundry holds with the signed ones."),
];

/// Knows every tool the blueprint names, which ones are rulers, and who may change them.
pub struct ToolRegistry {
    names: Vec<String>,
    makers: IndexSet<String>,
    tool_builders: Value,
    builtin: PathBuf,
    runs: PathBuf,
}

/// What `materialize` made: `index` is the tools.json record, `expected` maps each ready ruler to its sha256.
#[derive(Debug, Clone, Default)]
pub struct Materialized {
    pub index: Value,
    pub expected: IndexMap<String, String>,
}

fn agent_description(name: &str) -> Option<&'static str> {
    AGENT_TOOLS.iter().find(|(tool, _)| *tool == name).map(|(_, text)| *text)
}

fn tool_info(name: &str) -> Option<&'static str> {
    TOOL_INFO.iter().find(|(tool, _)| *tool == name).map(|(_, text)| *text)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect()
}

/// A path as Python's str(Path) writes it: repeated and trailing slashes and "." parts are dropped.
fn path_text(path: &Path) -> String {
    path.components().collect::<PathBuf>().to_string_lossy().into_owned()
}

impl ToolRegistry {
    /// builtin_dir None: assets/tools of this repository.
    pub fn new(blueprint: &Blueprint, builtin_dir: Option<&Path>, runs_dir: &Path) -> ToolRegistry {
        let mut names: IndexSet<String> = IndexSet::new();
        for task in blueprint.raw["tasks"].as_array().into_iter().flatten() {
            names.extend(strings(task.get("tools")));
        }
        let tool_builders = blueprint.raw.get("toolBuilders").filter(|v| py::truthy(v)).cloned().unwrap_or_else(|| json!({}));
        ToolRegistry {
            names: names.into_iter().collect(),
            makers: blueprint.maker_tools.clone(),
            tool_builders,
            builtin: builtin_dir.map_or_else(|| util::assets_dir().join("tools"), Path::to_path_buf),
            runs: runs_dir.to_path_buf(),
        }
    }

    /// Every tool named in any task's tools, in blueprint order.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// A tool that a lab task added (DESIGN.md §7.2) is not in the blueprint, so it is no ruler.
    pub fn is_ruler(&self, name: &str) -> bool {
        self.names.iter().any(|tool| tool == name) && !self.makers.contains(name)
    }

    /// The tasks that may build or change the tool: blueprint toolBuilders[name] (DESIGN §5.5 A).
    pub fn builders(&self, name: &str) -> Vec<String> {
        strings(self.tool_builders.get(name))
    }

    pub fn description(&self, name: &str) -> String {
        agent_description(name).or_else(|| tool_info(name)).unwrap_or("").to_string()
    }

    pub fn builtin_path(&self, name: &str) -> Option<PathBuf> {
        let path = self.builtin.join(format!("{}.py", name.replace('-', "_")));
        path.is_file().then_some(path)
    }

    /// The starting entries for the tools page, one per tool.
    pub fn seed_entries(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for name in &self.names {
            let ruler = self.is_ruler(name);
            let mut entry = Map::new();
            entry.insert("name".into(), json!(name));
            entry.insert("description".into(), json!(self.description(name)));
            entry.insert("ruler".into(), json!(ruler));
            entry.insert("builders".into(), json!(self.builders(name)));
            entry.insert("maker_tool".into(), json!(!ruler));
            if agent_description(name).is_some() {
                entry.insert("agent".into(), json!(true));
                entry.insert("status".into(), json!("ready"));
                entry.insert("path".into(), Value::Null);
                entry.insert("sha256".into(), Value::Null);
            } else {
                let path = self.builtin_path(name);
                let sha = match &path {
                    Some(file) => json!(util::sha256_file(file).map_err(|e| Error::other(e.to_string()))?),
                    None => Value::Null,
                };
                entry.insert("agent".into(), json!(false));
                entry.insert("status".into(), json!(if path.is_some() { "ready" } else { "missing" }));
                entry.insert("path".into(), path.as_deref().map_or(Value::Null, |p| json!(path_text(p))));
                entry.insert("sha256".into(), sha);
            }
            out.push(Value::Object(entry));
        }
        Ok(out)
    }

    /// Copy each tool's current file into dest/<tool>/<file>. Returns {"index", "expected"}.
    ///
    /// The file is the tools page's latest path when that file exists, else the built-in one. A relative page path
    /// is taken from runs/<order_id>/ (where the engine stores maker-built tools), not from the current directory.
    /// Each tool has its own folder, so two tools with the same file name never collide. "index" is the tools.json
    /// record (informational: verify_rulers never trusts it). "expected" maps each ready ruler to the sha256 the
    /// caller must keep in memory: the tools page's value["sha256"] when present, else the hash of the source file.
    pub fn materialize(&self, order_id: &str, store: &Store, dest: &Path, names: &[String]) -> Result<Materialized> {
        std::fs::create_dir_all(dest)?;
        let mut index = Map::new();
        let mut expected = IndexMap::new();
        for name in names {
            if let Some(description) = agent_description(name) {
                // the agents' own search: nothing to copy, nothing to check
                let ruler = self.is_ruler(name);
                let record = json!({
                    "description": description, "ruler": ruler, "builders": self.builders(name), "maker_tool": !ruler,
                    "agent": true, "status": "ready", "path": null, "sha256": null, "file": null,
                });
                index.insert(name.clone(), record);
                continue;
            }
            let value = match store.latest(order_id, "tools", name)? {
                Some(entry) if entry.value.is_object() => entry.value,
                _ => json!({}),
            };
            let ruler = self.is_ruler(name);
            let mut record = Map::new();
            let description = value.get("description").filter(|v| py::truthy(v)).cloned();
            record.insert("description".into(), description.unwrap_or_else(|| json!(self.description(name))));
            record.insert("ruler".into(), json!(ruler));
            let builders = self.builders(name);
            let builders = match (builders.is_empty(), value.get("builders").filter(|v| py::truthy(v))) {
                (false, _) => json!(builders),
                (true, Some(given)) => given.clone(),
                (true, None) => json!([]),
            };
            record.insert("builders".into(), builders);
            record.insert("maker_tool".into(), json!(!ruler));
            record.insert("agent".into(), json!(false));
            record.insert("status".into(), json!("missing"));
            record.insert("path".into(), Value::Null);
            record.insert("sha256".into(), Value::Null);
            record.insert("file".into(), Value::Null);
            if let Some(src) = self.source_for(order_id, &value, name) {
                let folder = dest.join(name);
                let link = folder.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
                if folder.is_dir() && !link {
                    std::fs::remove_dir_all(&folder)?;
                } else if folder.exists() || link {
                    std::fs::remove_file(&folder)?;
                }
                std::fs::create_dir_all(&folder)?;
                let Some(file) = src.file_name() else { continue };
                let target = folder.join(file);
                std::fs::copy(&src, &target)?;
                let mode = if ruler { 0o444 } else { 0o644 };
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))?;
                let registered = match value.get("sha256").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    Some(given) => given.to_string(),
                    None => util::sha256_file(&src).map_err(|e| Error::other(e.to_string()))?,
                };
                if ruler {
                    expected.insert(name.clone(), registered.clone());
                }
                record.insert("status".into(), json!("ready"));
                record.insert("path".into(), json!(path_text(&src)));
                record.insert("sha256".into(), json!(registered));
                record.insert("file".into(), json!(format!("{name}/{}", file.to_string_lossy())));
            }
            index.insert(name.clone(), Value::Object(record));
        }
        let index = Value::Object(index);
        std::fs::write(dest.join("tools.json"), py::dumps_pretty(&index, true, true) + "\n")?;
        Ok(Materialized { index, expected })
    }

    /// Plain clauses naming each problem with the rulers in dest. Empty list means all clear.
    ///
    /// expected maps ruler name to its sha256, as returned by materialize. Every regular file in dest/<name>/ must
    /// match it, so a maker cannot hide a change by editing tools.json or adding a second copy. dest/tools.json is
    /// read only to report whether it is readable. Nothing here raises.
    pub fn verify_rulers(&self, dest: &Path, expected: &IndexMap<String, String>) -> Vec<String> {
        let mut problems: Vec<String> = index_problem(&dest.join("tools.json")).into_iter().collect();
        let mut names: Vec<&String> = expected.keys().collect();
        names.sort();
        for name in names {
            problems.extend(ruler_problem(name, &dest.join(name), &expected[name]));
        }
        problems
    }

    /// DESIGN.md §7.2: the task lists the tool and writes "tools"; a ruler also needs the task to be its builder.
    pub fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool {
        if !task.has_tool(tool_name) || !task.writes_to("tools") {
            return false;
        }
        if self.is_ruler(tool_name) {
            return self.builders(tool_name).contains(&task.id);
        }
        true
    }

    /// Where the file of a tool comes from: the page's path (relative to the order's folder), else the built-in one.
    fn source_for(&self, order_id: &str, value: &Value, name: &str) -> Option<PathBuf> {
        if let Some(page_path) = value.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) {
            // Python's Path drops a trailing slash and repeated or "." parts; is_file needs the same path
            let mut candidate: PathBuf = Path::new(page_path).components().collect();
            if !candidate.is_absolute() {
                candidate = self.runs.join(order_id).join(candidate);
            }
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        self.builtin_path(name)
    }
}

/// Whether dest/tools.json can be read as a JSON object. Its contents are never trusted.
fn index_problem(path: &Path) -> Option<String> {
    if !path.is_file() {
        return Some("tools.json is missing from the tools folder".into());
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            let kind = if e.kind() == std::io::ErrorKind::PermissionDenied { "PermissionError" } else { "OSError" };
            return Some(format!("tools.json is malformed ({kind})"));
        }
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Some("tools.json is malformed (UnicodeDecodeError)".into());
    };
    match py::loads(text) {
        Err(_) => Some("tools.json is malformed (JSONDecodeError)".into()),
        Ok(Value::Object(_)) => None,
        Ok(_) => Some("tools.json is malformed (not an object)".into()),
    }
}

fn ruler_problem(name: &str, folder: &Path, want: &str) -> Option<String> {
    let changed = format!("{name} (file changed)");
    if folder.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Some(changed);
    }
    if !folder.is_dir() {
        return Some(format!("{name} (file is missing)"));
    }
    let Ok(read) = std::fs::read_dir(folder) else {
        return Some(changed);
    };
    let mut entries: Vec<PathBuf> = read.filter_map(|entry| entry.ok().map(|e| e.path())).collect();
    if entries.is_empty() {
        return Some(format!("{name} (file is missing)"));
    }
    entries.sort();
    for path in entries {
        let link = path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
        if link || !path.is_file() {
            return Some(changed);
        }
        match util::sha256_file(&path) {
            Ok(hash) if hash == want => {}
            _ => return Some(changed),
        }
    }
    None
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
