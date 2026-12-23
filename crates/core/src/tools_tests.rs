//! Tests for tools.rs: the registry, the rulers and their copies, and who may change a tool. The built-in tools' own
//! programs are tested in Python (assets/tests/test_builtin_tools.py).

use super::*;
use crate::store::Put;
use crate::util::sha256_file;
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;

const BUILTIN_TOOLS: [&str; 11] = [
    "run-corners", "check-settling", "check-rules", "xor-layout", "extract-wiring", "precheck-gds", "compare-checksum",
    "compare-to-reference", "seal-tests", "read-pdk", "score-hidden-set",
];

fn builtin_dir() -> PathBuf {
    util::assets_dir().join("tools")
}

fn registry(runs: &Path) -> (Blueprint, ToolRegistry) {
    let bp = Blueprint::load(None).expect("the blueprint loads");
    let reg = ToolRegistry::new(&bp, Some(&builtin_dir()), runs);
    (bp, reg)
}

/// The store the Python FakeStore stood for: each (order, tool) gets its newest tools-page value.
fn store_with(entries: &[(&str, &str, Value)]) -> Store {
    let store = Store::memory().expect("a memory store opens");
    for order in ["order-1", "o"] {
        store.create_order(order, "Test order", &json!({}), &json!({}), &[]).expect("the order is made");
    }
    for (order, tool, value) in entries {
        store.put_entry(order, "tools", tool, value, Put::by("person")).expect("the entry is written");
    }
    store
}

fn sha(path: &Path) -> String {
    sha256_file(path).expect("the file can be read")
}

fn expected_of(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn test_registry_counts() {
    let runs = tempfile::tempdir().unwrap();
    let (bp, reg) = registry(runs.path());
    let names = reg.names();
    assert_eq!(names.len(), 40);
    assert_eq!(names.iter().collect::<HashSet<_>>().len(), 40);
    let rulers: Vec<&String> = names.iter().filter(|n| reg.is_ruler(n)).collect();
    let makers: Vec<&String> = names.iter().filter(|n| !reg.is_ruler(n)).collect();
    assert_eq!(makers.len(), 15);
    assert_eq!(rulers.len(), 25);
    let maker_set: IndexSet<String> = makers.into_iter().cloned().collect();
    assert_eq!(maker_set, bp.maker_tools);
}

#[test]
fn test_every_tool_has_a_description() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    for name in reg.names() {
        assert!(!reg.description(name).trim().is_empty(), "{name}");
    }
}

#[test]
fn test_builders_come_from_tool_builders_only() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    // blueprint toolBuilders (DESIGN §5.5 A): only the rulers the flow-check kit and physics-budget build have builders
    assert_eq!(reg.builders("physics-budget"), ["physics-budget"]);
    assert_eq!(reg.builders("read-pdk"), ["flow-check"]);
    assert_eq!(reg.builders("check-rules"), ["flow-check"]);
    assert!(reg.builders("trace-model").is_empty()); // a maker tool: tasks write it, but nobody is a ruler builder
    assert!(reg.builders("compare-to-reference").is_empty());
    assert!(reg.builders("system-model").is_empty());
}

#[test]
fn test_no_task_may_change_a_ruler_except_its_builder() {
    // Only physics-budget (its own ruler) and flow-check (four kit rulers) may change a ruler (DESIGN §5.5 A).
    let runs = tempfile::tempdir().unwrap();
    let (bp, reg) = registry(runs.path());
    let allowed: HashSet<(&str, &str)> = [
        ("physics-budget", "physics-budget"),
        ("flow-check", "read-pdk"),
        ("flow-check", "check-rules"),
        ("flow-check", "extract-wiring"),
        ("flow-check", "precheck-gds"),
    ]
    .into_iter()
    .collect();
    let mut changers: HashSet<(String, String)> = HashSet::new();
    for task in bp.tasks.values() {
        for tool in &task.tools {
            if reg.is_ruler(tool) && reg.may_change(task, tool) {
                changers.insert((task.id.clone(), tool.clone()));
            }
        }
    }
    let changers: HashSet<(&str, &str)> = changers.iter().map(|(t, n)| (t.as_str(), n.as_str())).collect();
    assert_eq!(changers, allowed);
}

#[test]
fn test_seed_entries_statuses() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let seeds = reg.seed_entries().unwrap();
    let entries: IndexMap<String, Value> =
        seeds.into_iter().map(|e| (e["name"].as_str().unwrap().to_string(), e)).collect();
    assert_eq!(entries.len(), 40);
    let ready: HashSet<&str> = entries.iter().filter(|(_, e)| e["status"] == "ready").map(|(n, _)| n.as_str()).collect();
    let mut want: HashSet<&str> = BUILTIN_TOOLS.into_iter().collect();
    want.insert("search-papers");
    assert_eq!(ready, want);
    for name in BUILTIN_TOOLS {
        assert!(entries[name]["path"].is_string() && entries[name]["sha256"].is_string(), "{name}");
    }
    for (name, e) in &entries {
        if !ready.contains(name.as_str()) {
            assert!(e["status"] == "missing" && e["path"].is_null() && e["sha256"].is_null(), "{name}");
        }
    }
    assert_eq!(entries["run-corners"]["ruler"], true);
    assert_eq!(entries["trace-model"]["ruler"], false);
    assert_eq!(entries["run-corners"]["maker_tool"], false);
    assert_eq!(entries["trace-model"]["maker_tool"], true);
    assert_eq!(entries["search-papers"]["agent"], true);
    assert!(entries["search-papers"]["path"].is_null());
    assert_eq!(entries["search-papers"]["description"], "Agents search the web themselves (WebSearch, WebFetch).");
}

#[test]
fn test_agent_tool_is_listed_ready_and_never_copied() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let store = store_with(&[]);
    let names = ["search-papers".to_string(), "run-corners".to_string()];
    let out = reg.materialize("order-1", &store, &dest.path().join("tools"), &names).unwrap();
    let rec = &out.index["search-papers"];
    assert!(rec["status"] == "ready" && rec["file"].is_null() && rec["agent"] == true);
    assert_eq!(rec["maker_tool"], false);
    assert!(!dest.path().join("tools/search-papers").exists());
    assert!(!out.expected.contains_key("search-papers"));
    assert!(reg.verify_rulers(&dest.path().join("tools"), &out.expected).is_empty());
}

#[test]
fn test_builtin_path_maps_dashes_to_underscores() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    assert_eq!(reg.builtin_path("run-corners"), Some(builtin_dir().join("run_corners.py")));
    assert_eq!(reg.builtin_path("physics-budget"), None);
}

#[test]
fn test_materialize_and_verify_rulers() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let store = store_with(&[]);
    let names = ["run-corners", "trace-model", "physics-budget"].map(str::to_string);
    let out = reg.materialize("order-1", &store, &dest, &names).unwrap();
    let record = &out.index;
    assert_eq!(record["run-corners"]["status"], "ready");
    assert_eq!(record["run-corners"]["ruler"], true);
    assert_eq!(record["trace-model"]["status"], "missing");
    assert_eq!(record["physics-budget"]["status"], "missing");
    // only ready rulers have an expected checksum
    assert_eq!(out.expected.keys().collect::<Vec<_>>(), ["run-corners"]);
    assert_eq!(out.expected["run-corners"], sha(&builtin_dir().join("run_corners.py")));
    let copy = dest.join("run-corners/run_corners.py");
    assert!(copy.exists());
    assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, 0o444);
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());

    // a modified ruler copy is caught
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o644)).unwrap();
    let text = std::fs::read_to_string(&copy).unwrap();
    std::fs::write(&copy, text + "\n# tampered\n").unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_maker_cannot_hide_a_ruler_change_by_rewriting_tools_json() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let store = store_with(&[]);
    let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
    let copy = dest.join("run-corners/run_corners.py");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&copy, "print('tampered')\n").unwrap();
    let mut index: Value = serde_json::from_str(&std::fs::read_to_string(dest.join("tools.json")).unwrap()).unwrap();
    index["run-corners"]["sha256"] = json!(sha(&copy));
    index["run-corners"]["ruler"] = json!(false);
    std::fs::write(dest.join("tools.json"), index.to_string()).unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_missing_ruler_file_is_reported() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let store = store_with(&[]);
    let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
    let copy = dest.join("run-corners/run_corners.py");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::remove_file(&copy).unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file is missing)"]);
}

#[test]
fn test_malformed_tools_json_is_reported_not_raised() {
    for content in ["{not json", "[1, 2]", ""] {
        let runs = tempfile::tempdir().unwrap();
        let (_, reg) = registry(runs.path());
        let dest = tempfile::tempdir().unwrap();
        let dest = dest.path().join("tools");
        let store = store_with(&[]);
        let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
        std::fs::write(dest.join("tools.json"), content).unwrap();
        let problems = reg.verify_rulers(&dest, &out.expected);
        assert!(problems.iter().any(|p| p.starts_with("tools.json is malformed")), "{content:?}: {problems:?}");
        assert!(!problems.contains(&"run-corners (file changed)".to_string()), "{content:?}: {problems:?}");
    }
}

#[test]
fn test_missing_tools_json_is_reported() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let store = store_with(&[]);
    let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
    std::fs::remove_file(dest.join("tools.json")).unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["tools.json is missing from the tools folder"]);
}

#[test]
fn test_same_file_name_tools_do_not_collide() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src = tempfile::tempdir().unwrap();
    let src_a = src.path().join("a/helper.py");
    let src_b = src.path().join("b/helper.py");
    std::fs::create_dir_all(src_a.parent().unwrap()).unwrap();
    std::fs::create_dir_all(src_b.parent().unwrap()).unwrap();
    std::fs::write(&src_a, "print('a')\n").unwrap();
    std::fs::write(&src_b, "print('b')\n").unwrap();
    let store = store_with(&[
        ("o", "run-corners", json!({"path": src_a.to_string_lossy()})),
        ("o", "check-rules", json!({"path": src_b.to_string_lossy()})),
    ]);
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("t");
    let names = ["run-corners", "check-rules"].map(str::to_string);
    let out = reg.materialize("o", &store, &dest, &names).unwrap();
    assert_eq!(std::fs::read_to_string(dest.join("run-corners/helper.py")).unwrap(), "print('a')\n");
    assert_eq!(std::fs::read_to_string(dest.join("check-rules/helper.py")).unwrap(), "print('b')\n");
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
}

#[test]
fn test_materialize_prefers_the_page_path() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("my_run_corners.py");
    std::fs::write(&src, "print('{\"ok\": true}')\n").unwrap();
    let store = store_with(&[("order-1", "run-corners", json!({"path": src.to_string_lossy(), "sha256": null}))]);
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
    assert_eq!(out.index["run-corners"]["path"], src.to_string_lossy().as_ref());
    assert!(dest.join("run-corners/my_run_corners.py").exists());
    assert_eq!(out.expected["run-corners"], sha(&src));
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
}

#[test]
fn test_page_checksum_is_the_expected_one() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("run_corners_src.py");
    std::fs::write(&src, "print(1)\n").unwrap();
    let store = store_with(&[("o", "run-corners", json!({"path": src.to_string_lossy(), "sha256": "f".repeat(64)}))]);
    let dest = tempfile::tempdir().unwrap();
    let out = reg.materialize("o", &store, &dest.path().join("t"), &["run-corners".to_string()]).unwrap();
    assert_eq!(out.expected, expected_of(&[("run-corners", &"f".repeat(64))]));
}

#[test]
fn test_verify_rulers_detects_source_change() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("run_corners_src.py");
    std::fs::write(&src, "print(1)\n").unwrap();
    let store = store_with(&[("o", "run-corners", json!({"path": src.to_string_lossy()}))]);
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("t");
    let out = reg.materialize("o", &store, &dest, &["run-corners".to_string()]).unwrap();
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
    // the source changing after materialize does not affect the copy, which still matches
    std::fs::write(&src, "print(2)\n").unwrap();
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
    // a changed copy is caught against the hash taken from the source at materialize time
    let copy = dest.join("run-corners/run_corners_src.py");
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&copy, "print(3)\n").unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_may_change_rules() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let task = |id: &str, tools: &[&str], writes: &[&str]| TaskDef {
        id: id.into(),
        tools: tools.iter().map(|t| t.to_string()).collect(),
        writes: writes.iter().map(|w| w.to_string()).collect(),
        ..TaskDef::default()
    };
    let trace_ops = task("trace-ops", &["trace-model", "compare-to-reference"], &["orders", "tools"]);
    assert!(reg.may_change(&trace_ops, "trace-model")); // a maker tool it lists and may write
    let fake_builder = task("fake", &["check-rules"], &["tools"]);
    assert!(!reg.may_change(&fake_builder, "check-rules")); // ruler, not a builder
    let no_tools_write = task("pick-process", &["physics-budget"], &["orders"]);
    assert!(!reg.may_change(&no_tools_write, "physics-budget")); // does not write tools
    let not_listed = task("trace-ops", &["trace-model"], &["tools"]);
    assert!(!reg.may_change(&not_listed, "compare-to-reference"));
    // compare-to-reference is a ruler; trace-ops lists it and writes tools, but is not in its toolBuilders
    assert!(!reg.may_change(&trace_ops, "compare-to-reference"));
}

#[test]
fn test_maker_built_tool_under_runs_dir_is_materialized_not_builtin() {
    let runs = tempfile::tempdir().unwrap();
    let stored = runs.path().join("order-1/pages/tools/run-corners/0123456789abcdef/run_corners.py");
    std::fs::create_dir_all(stored.parent().unwrap()).unwrap();
    std::fs::write(&stored, "print('made by the maker')\n").unwrap();
    let (_, reg) = registry(runs.path());
    let rel = "pages/tools/run-corners/0123456789abcdef/run_corners.py";
    let store = store_with(&[("order-1", "run-corners", json!({"path": rel, "sha256": null}))]);
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store, &dest, &["run-corners".to_string()]).unwrap();
    let copied = dest.join("run-corners/run_corners.py");
    assert_eq!(std::fs::read_to_string(&copied).unwrap(), "print('made by the maker')\n");
    assert_eq!(out.index["run-corners"]["path"], stored.to_string_lossy().as_ref());
    assert_eq!(out.expected["run-corners"], sha(&stored));
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
}

#[test]
fn test_relative_page_path_is_not_read_from_the_current_directory() {
    // The Python test also changes into a folder that holds such a file; the current folder is not changed here.
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let store = store_with(&[("order-1", "run-corners", json!({"path": "pages/tools/x/run_corners.py"}))]);
    let dest = tempfile::tempdir().unwrap();
    let out = reg.materialize("order-1", &store, &dest.path().join("t"), &["run-corners".to_string()]).unwrap();
    assert_eq!(out.index["run-corners"]["path"], builtin_dir().join("run_corners.py").to_string_lossy().as_ref());
}

#[test]
fn test_materialize_sets_the_file_modes() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("trace.py");
    std::fs::write(&src, "print(1)\n").unwrap();
    let store = store_with(&[("order-1", "trace-model", json!({"path": src.to_string_lossy()}))]);
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let names = ["run-corners", "trace-model"].map(str::to_string);
    reg.materialize("order-1", &store, &dest, &names).unwrap();
    let mode = |p: PathBuf| p.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dest.join("run-corners/run_corners.py")), 0o444); // a ruler is read only
    assert_eq!(mode(dest.join("trace-model/trace.py")), 0o644); // a maker tool stays writable by its owner
}

#[test]
fn test_materialize_twice_replaces_the_older_folder() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src = tempfile::tempdir().unwrap();
    let one = src.path().join("one/one.py");
    let two = src.path().join("two/two.py");
    std::fs::create_dir_all(one.parent().unwrap()).unwrap();
    std::fs::create_dir_all(two.parent().unwrap()).unwrap();
    std::fs::write(&one, "print(1)\n").unwrap();
    std::fs::write(&two, "print(2)\n").unwrap();
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let names = ["run-corners".to_string()];
    let first = store_with(&[("order-1", "run-corners", json!({"path": one.to_string_lossy()}))]);
    reg.materialize("order-1", &first, &dest, &names).unwrap();
    let second = store_with(&[("order-1", "run-corners", json!({"path": two.to_string_lossy()}))]);
    let out = reg.materialize("order-1", &second, &dest, &names).unwrap();
    let files: Vec<String> = std::fs::read_dir(dest.join("run-corners"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files, ["two.py"]);
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
}

#[test]
fn test_verify_rulers_catches_a_file_that_became_a_link() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store_with(&[]), &dest, &["run-corners".to_string()]).unwrap();
    let copy = dest.join("run-corners/run_corners.py");
    std::fs::remove_file(&copy).unwrap();
    std::os::unix::fs::symlink(builtin_dir().join("run_corners.py"), &copy).unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_verify_rulers_catches_a_folder_that_became_a_link() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store_with(&[]), &dest, &["run-corners".to_string()]).unwrap();
    let moved = dest.parent().unwrap().join("elsewhere");
    std::fs::rename(dest.join("run-corners"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, dest.join("run-corners")).unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_verify_rulers_catches_a_second_file_beside_the_good_one() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store_with(&[]), &dest, &["run-corners".to_string()]).unwrap();
    std::fs::write(dest.join("run-corners/extra.py"), "print('extra')\n").unwrap();
    assert_eq!(reg.verify_rulers(&dest, &out.expected), ["run-corners (file changed)"]);
}

#[test]
fn test_the_description_on_the_tools_page_is_used() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let store = store_with(&[("order-1", "run-corners", json!({"description": "My own words"}))]);
    let dest = tempfile::tempdir().unwrap();
    let out = reg.materialize("order-1", &store, &dest.path().join("t"), &["run-corners".to_string()]).unwrap();
    assert_eq!(out.index["run-corners"]["description"], "My own words");
}

#[test]
fn test_tools_json_is_written_with_sorted_keys() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let names = ["trace-model", "run-corners"].map(str::to_string);
    reg.materialize("order-1", &store_with(&[]), &dest, &names).unwrap();
    let text = std::fs::read_to_string(dest.join("tools.json")).unwrap();
    assert!(text.ends_with("}\n"));
    let at = |key: &str| text.find(&format!("\"{key}\"")).unwrap();
    assert!(at("run-corners") < at("trace-model"), "top-level keys sorted");
    assert!(at("builders") < at("description"), "record keys sorted");
    assert!(at("description") < at("sha256"), "record keys sorted");
}

#[test]
fn test_a_page_path_with_a_trailing_slash_finds_the_file() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let src_dir = tempfile::tempdir().unwrap();
    let src = src_dir.path().join("x.py");
    std::fs::write(&src, "print(1)\n").unwrap();
    let with_slash = format!("{}/", src.to_string_lossy());
    let store = store_with(&[("order-1", "run-corners", json!({"path": with_slash}))]);
    let dest = tempfile::tempdir().unwrap();
    let out = reg.materialize("order-1", &store, &dest.path().join("t"), &["run-corners".to_string()]).unwrap();
    assert_eq!(out.index["run-corners"]["path"], src.to_string_lossy().as_ref());
}

#[test]
fn test_tools_json_written_by_python_may_hold_nan() {
    let runs = tempfile::tempdir().unwrap();
    let (_, reg) = registry(runs.path());
    let dest = tempfile::tempdir().unwrap();
    let dest = dest.path().join("tools");
    let out = reg.materialize("order-1", &store_with(&[]), &dest, &["run-corners".to_string()]).unwrap();
    std::fs::write(dest.join("tools.json"), "{\"run-corners\": {\"score\": NaN, \"big\": Infinity}}").unwrap();
    assert!(reg.verify_rulers(&dest, &out.expected).is_empty());
}
