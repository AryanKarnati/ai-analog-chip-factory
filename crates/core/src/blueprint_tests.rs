//! Tests for blueprint.rs: loading, tool and validation rules, and the work graph (step, rank, extra uses).

use super::*;
use crate::contracts::TaskDef;
use crate::util::blueprint_json;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

const DERIVED_JSON: &str = "parallel/src/data_derived.json";
const GRAPH_JS: &str = "parallel/src/graph.js";
/// Python's Graph (factory/blueprint.py) on the real blueprint, printed with json.dumps: rank, remaining, critical and
/// before of two tasks.
const PYTHON_GRAPH: &str = concat!(
    r#"{"rank": ["survey-prior", "define-evals", "run-reference", "trace-ops", "sign-access", "se"#,
    r#"t-envelope", "cost-schedule", "noise-probe", "physics-budget", "set-targets", "device-data"#,
    r#"", "fold-weights", "clear-rights", "profile-ranges", "plan-test-yield", "system-spec", "pi"#,
    r#"ck-process", "sweep-head", "sweep-l01-08", "sweep-l09-16", "sweep-l17-24", "sweep-l25-32","#,
    r#" "freeze-spec", "plan-charge", "plan-current", "plan-time", "allow-round", "pick-plan", "f"#,
    r#"low-check", "event-chain", "mvm-circuit", "bias-circuit", "attn-circuit", "dft-circuit", ""#,
    r#"elem-circuit", "embed-circuit", "kv-circuit", "link-circuit", "restore-circuit", "mvm-layo"#,
    r#"ut", "pick-circuit", "timing-circuit", "pad-ring", "bias-layout", "attn-layout", "dft-layo"#,
    r#"ut", "elem-layout", "link-layout", "restore-layout", "compile-weights", "timing-layout", ""#,
    r#"tokenio-layout", "floorplan", "package-plan", "assemble-chip", "fault-sim", "finish-gdsii""#,
    r#", "predict-lock", "sign-tapeout", "seal-tests", "lab-argmax", "lab-kv", "lab-link", "lab-r"#,
    r#"estore", "foundry-accept"], "remaining": {"foundry-accept": 0, "sign-tapeout": 1, "predict"#,
    r#"-lock": 2, "finish-gdsii": 2, "fault-sim": 3, "assemble-chip": 3, "compile-weights": 4, "t"#,
    r#"iming-layout": 4, "tokenio-layout": 4, "dft-layout": 4, "link-layout": 4, "restore-layout""#,
    r#": 4, "elem-layout": 4, "attn-layout": 4, "mvm-layout": 5, "timing-circuit": 5, "pick-circu"#,
    r#"it": 5, "package-plan": 4, "floorplan": 4, "dft-circuit": 5, "link-circuit": 5, "restore-c"#,
    r#"ircuit": 5, "embed-circuit": 5, "elem-circuit": 5, "attn-circuit": 5, "kv-circuit": 5, "mv"#,
    r#"m-circuit": 6, "event-chain": 6, "bias-layout": 4, "pad-ring": 5, "pick-plan": 7, "bias-ci"#,
    r#"rcuit": 5, "flow-check": 6, "freeze-spec": 8, "pick-process": 9, "allow-round": 8, "lab-li"#,
    r#"nk": 0, "lab-restore": 0, "lab-argmax": 0, "lab-kv": 0, "device-data": 10, "plan-time": 8,"#,
    r#" "plan-charge": 8, "plan-current": 8, "plan-test-yield": 9, "system-spec": 9, "sweep-head""#,
    r#": 9, "sweep-l25-32": 9, "sweep-l17-24": 9, "sweep-l09-16": 9, "sweep-l01-08": 9, "cost-sch"#,
    r#"edule": 10, "sign-access": 11, "physics-budget": 10, "noise-probe": 10, "set-targets": 10,"#,
    r#" "profile-ranges": 9, "fold-weights": 10, "clear-rights": 9, "set-envelope": 10, "survey-p"#,
    r#"rior": 12, "seal-tests": 0, "run-reference": 11, "define-evals": 11, "trace-ops": 11}, "cr"#,
    r#"itical": ["assemble-chip", "compile-weights", "device-data", "event-chain", "fault-sim", ""#,
    r#"finish-gdsii", "foundry-accept", "freeze-spec", "mvm-circuit", "mvm-layout", "pick-circuit"#,
    r#"", "pick-plan", "pick-process", "predict-lock", "sign-access", "sign-tapeout", "survey-pri"#,
    r#"or", "timing-circuit", "timing-layout", "tokenio-layout"], "before": {"sign-access": ["sur"#,
    r#"vey-prior"], "foundry-accept": ["survey-prior", "define-evals", "run-reference", "trace-op"#,
    r#"s", "sign-access", "set-envelope", "cost-schedule", "noise-probe", "physics-budget", "set-"#,
    r#"targets", "device-data", "fold-weights", "clear-rights", "profile-ranges", "plan-test-yiel"#,
    r#"d", "system-spec", "pick-process", "sweep-head", "sweep-l01-08", "sweep-l09-16", "sweep-l1"#,
    r#"7-24", "sweep-l25-32", "freeze-spec", "plan-charge", "plan-current", "plan-time", "allow-r"#,
    r#"ound", "pick-plan", "flow-check", "event-chain", "mvm-circuit", "bias-circuit", "attn-circ"#,
    r#"uit", "dft-circuit", "elem-circuit", "embed-circuit", "kv-circuit", "link-circuit", "resto"#,
    r#"re-circuit", "mvm-layout", "pick-circuit", "timing-circuit", "pad-ring", "bias-layout", "a"#,
    r#"ttn-layout", "dft-layout", "elem-layout", "link-layout", "restore-layout", "compile-weight"#,
    r#"s", "timing-layout", "tokenio-layout", "floorplan", "package-plan", "assemble-chip", "faul"#,
    r#"t-sim", "finish-gdsii", "predict-lock", "sign-tapeout", "lab-argmax", "lab-kv", "lab-link""#,
    r#", "lab-restore"]}}"#
);

fn repo_file(name: &str) -> std::path::PathBuf {
    crate::util::repo_root().join(name)
}

fn load() -> Blueprint {
    Blueprint::load(None).expect("the blueprint loads")
}

fn derived() -> Value {
    let text = std::fs::read_to_string(repo_file(DERIVED_JSON)).expect("data_derived.json is there");
    serde_json::from_str(&text).expect("data_derived.json is JSON")
}

fn task(id: &str, stage: &str, lane: &str, needs: &[&str]) -> TaskDef {
    TaskDef {
        id: id.into(),
        name: id.into(),
        stage: stage.into(),
        lane: lane.into(),
        flow: (1, 1),
        kind: "make".into(),
        needs: needs.iter().map(|n| n.to_string()).collect(),
        ..TaskDef::default()
    }
}

fn task_list(bp: &Blueprint) -> Vec<TaskDef> {
    bp.tasks.values().cloned().collect()
}

fn first_stage_and_lane(bp: &Blueprint) -> (String, String) {
    let stage = bp.stage_order[0].clone();
    let lane = bp.stages[&stage]["lanes"][0]["id"].as_str().expect("a lane has an id").to_string();
    (stage, lane)
}

fn expected_list(value: &Value) -> Vec<String> {
    value.as_array().expect("a list").iter().map(|v| v.as_str().expect("text").to_string()).collect()
}

#[test]
fn test_loads_65_tasks() {
    let bp = load();
    assert_eq!(bp.tasks.len(), 65);
    assert_eq!(bp.tasks.keys().cloned().collect::<Vec<_>>(), bp.tasks.values().map(|t| t.id.clone()).collect::<Vec<_>>());
    let stage_ids: Vec<String> =
        bp.raw["stages"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(bp.stage_order, stage_ids);
    assert_eq!(bp.stage_order.len(), 4);
}

#[test]
fn test_validate_clean() {
    assert!(load().validate().is_empty());
}

#[test]
fn test_tasks_that_ask_for_published_figures_get_the_web() {
    let bp = load();
    let web: Vec<&str> = bp.tasks.values().filter(|t| t.needs_web()).map(|t| t.id.as_str()).collect();
    for id in ["survey-prior", "cost-schedule", "noise-probe", "physics-budget", "plan-test-yield", "allow-round"] {
        assert!(web.contains(&id), "{id} is not among {web:?}");
    }
    for id in ["trace-ops", "run-reference", "mvm-layout", "assemble-chip"] {
        assert!(!web.contains(&id), "{id} asks for nothing from outside");
    }
}

#[test]
fn test_tool_names_and_maker_tools() {
    let bp = load();
    assert_eq!(bp.tool_names().len(), 40);
    let mut sorted = bp.tool_names();
    sorted.sort();
    assert_eq!(bp.tool_names(), sorted);
    assert_eq!(bp.maker_tools.len(), 15);
}

#[test]
fn test_ruler_and_builders() {
    let bp = load();
    assert!(bp.is_ruler("check-rules"));
    assert!(!bp.is_ruler("chip-sim"));
    assert_eq!(bp.tool_builders("physics-budget"), vec!["physics-budget".to_string()]);
    assert!(bp.tool_builders("precheck-gds").iter().any(|b| b == "flow-check"));
}

#[test]
fn test_task_dicts_are_copies() {
    let bp = load();
    let mut dicts = bp.task_dicts();
    assert_eq!(dicts, bp.raw["tasks"].as_array().unwrap().clone());
    dicts[0]["name"] = Value::String("changed".into());
    assert_ne!(bp.raw["tasks"][0]["name"], "changed");
}

#[test]
fn test_req_ids_sorted() {
    let ids = load().req_ids();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(ids, sorted);
}

#[test]
fn test_step_matches_derived() {
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    let want = derived()["step"].clone();
    for (id, step) in &g.step {
        assert_eq!(Value::from(*step), want[id], "step of {id}");
    }
    assert_eq!(g.step.len(), want.as_object().unwrap().len());
    assert_eq!(g.max_step, 13);
}

#[test]
fn test_per_step_counts_match_derived() {
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    let mut counts: BTreeMap<i64, i64> = BTreeMap::new();
    for s in g.step.values() {
        *counts.entry(*s).or_default() += 1;
    }
    let want: BTreeMap<i64, i64> = derived()["summary"]["perStep"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.parse().unwrap(), v.as_i64().unwrap()))
        .collect();
    assert_eq!(counts, want);
}

#[test]
fn test_rank_remaining_critical_and_before_match_python() {
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    let want: Value = serde_json::from_str(PYTHON_GRAPH).unwrap();
    assert_eq!(g.rank, expected_list(&want["rank"]));
    let remaining: BTreeMap<String, i64> = g.remaining.iter().map(|(k, v)| (k.clone(), *v)).collect();
    let want_remaining: BTreeMap<String, i64> =
        want["remaining"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_i64().unwrap())).collect();
    assert_eq!(remaining, want_remaining);
    let mut critical: Vec<String> = g.critical.iter().cloned().collect();
    critical.sort();
    assert_eq!(critical, expected_list(&want["critical"]));
    for (id, upstream) in want["before"].as_object().unwrap() {
        assert_eq!(g.before(id).as_slice(), expected_list(upstream).as_slice(), "before {id}");
    }
}

#[test]
fn test_rank_matches_graph_js() {
    if std::process::Command::new("node").arg("--version").output().is_err() {
        eprintln!("node is not installed: skipped");
        return;
    }
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    let src = std::fs::read_to_string(repo_file(GRAPH_JS)).unwrap();
    let lines: Vec<&str> = src.lines().collect();
    let start = lines.iter().position(|l| l.contains("const feeds = {}")).expect("graph.js has the feeds");
    let end = lines
        .iter()
        .position(|l| l.contains("(a < b ? -1 : a > b ? 1 : 0));"))
        .expect("graph.js has the RANK comparator");
    let preamble = "const fs = require('fs');\n\
        const spec = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));\n\
        const T = spec.tasks;\n\
        const byId = {};\n\
        T.forEach(t => { byId[t.id] = t; });\n\
        const stageById = {};\n\
        spec.stages.forEach((s, i) => { s.idx = i; stageById[s.id] = s; });\n";
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("rank_check.js");
    let body = format!("{preamble}{}\nconsole.log(JSON.stringify(RANK));\n", lines[start..=end].join("\n"));
    std::fs::write(&script, body).unwrap();
    let out = std::process::Command::new("node")
        .arg(&script)
        .arg(blueprint_json())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let js_rank: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(g.rank, js_rank);
}

#[test]
fn test_extra_uses_shows_in_used_by_and_dependents() {
    let bp = load();
    let (stage, lane) = first_stage_and_lane(&bp);
    let mut lab = task("lab-q24", &stage, &lane, &[]);
    lab.kind = "lab".into();
    lab.dynamic = true;
    let mut tasks = task_list(&bp);
    tasks.push(lab);
    let extra: IndexMap<String, Vec<String>> = IndexMap::from([("plan-current".to_string(), vec!["lab-q24".to_string()])]);
    let g = Graph::new(&tasks, &bp.stage_order, &extra).unwrap();
    assert!(g.used_by["lab-q24"].iter().any(|u| u == "plan-current"));
    assert!(g.uses_of("plan-current").iter().any(|u| u == "lab-q24"));
    assert!(g.dependents("lab-q24").iter().any(|d| d == "plan-current"));
    let plain = Graph::new(&tasks, &bp.stage_order, &IndexMap::new()).unwrap();
    assert!(!plain.used_by["lab-q24"].iter().any(|u| u == "plan-current"));
}

#[test]
fn test_dependents_have_no_duplicates() {
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    for tid in bp.tasks.keys() {
        let deps = g.dependents(tid);
        let unique: HashSet<&String> = deps.iter().collect();
        assert_eq!(deps.len(), unique.len());
    }
}

#[test]
fn test_critical_contains_finish_tasks() {
    let bp = load();
    let g = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    assert!(g.critical.contains("foundry-accept"));
    assert!(g.critical.contains("sign-tapeout"));
}

#[test]
fn test_cycle_raises_value_error() {
    let bp = load();
    let (stage, lane) = first_stage_and_lane(&bp);
    let tasks = [task("a", &stage, &lane, &["b"]), task("b", &stage, &lane, &["a"])];
    let err = Graph::new(&tasks, &bp.stage_order, &IndexMap::new()).unwrap_err();
    assert_eq!(err.kind(), "ValueError");
    assert_eq!(err.to_string(), "cycle in needs among: a, b");
}

#[test]
fn test_before_is_everything_upstream_except_what_runs_after() {
    let bp = load();
    let graph = Graph::new(&task_list(&bp), &bp.stage_order, &IndexMap::new()).unwrap();
    assert_eq!(graph.before("sign-access").as_slice(), ["survey-prior".to_string()].as_slice());
    let before = graph.before("foundry-accept");
    for t in ["sign-tapeout", "finish-gdsii", "attn-layout", "lab-kv", "trace-ops"] {
        assert!(before.iter().any(|b| b == t), "{t} is upstream of foundry-accept");
    }
    assert!(!before.iter().any(|b| b == "foundry-accept"));
    let in_rank_order: Vec<&String> = graph.rank.iter().filter(|t| before.contains(t)).collect();
    assert_eq!(before.iter().collect::<Vec<_>>(), in_rank_order);
    let asked = Graph::new(
        &task_list(&bp),
        &bp.stage_order,
        &IndexMap::from([("survey-prior".to_string(), vec!["lab-kv".to_string(), "define-evals".to_string()])]),
    )
    .unwrap();
    assert!(asked.tasks["lab-kv"].needs.iter().any(|n| n == "sign-access"));
    let mut got: Vec<String> = asked.before("sign-access").to_vec();
    got.sort();
    assert_eq!(got, vec!["define-evals".to_string(), "survey-prior".to_string()]);
}

#[test]
fn test_a_blueprint_without_a_needed_part_is_invalid() {
    let mut raw: Value = serde_json::from_str(&std::fs::read_to_string(blueprint_json()).unwrap()).unwrap();
    raw.as_object_mut().unwrap().remove("makerTools");
    let err = Blueprint::new(raw).unwrap_err();
    assert_eq!(err.kind(), "ValueError");
    assert_eq!(err.to_string(), "the blueprint has no makerTools");
}

/// The real blueprint with one change, read back and checked: the problems validate reports.
fn broken(change: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut raw: Value = serde_json::from_str(&std::fs::read_to_string(blueprint_json()).unwrap()).unwrap();
    change(&mut raw);
    Blueprint::new(raw).unwrap().validate()
}

fn task_of<'a>(raw: &'a mut Value, id: &str) -> &'a mut Value {
    raw["tasks"].as_array_mut().unwrap().iter_mut().find(|t| t["id"] == id).unwrap()
}

#[test]
fn test_validate_reports_each_kind_of_problem() {
    let unknown_need = broken(|r| task_of(r, "sign-access")["needs"] = json!(["ghost-task"]));
    assert_eq!(unknown_need, ["sign-access: unknown need 'ghost-task'"]);
    assert_eq!(broken(|r| task_of(r, "sign-access")["uses"] = json!(["ghost-task"])), ["sign-access: unknown use 'ghost-task'"]);
    assert_eq!(
        broken(|r| {
            let t = task_of(r, "sign-access");
            t["needs"] = json!(["survey-prior"]);
            t["uses"] = json!(["survey-prior"]);
        }),
        ["sign-access: 'survey-prior' is both a need and a use"]
    );
    assert_eq!(broken(|r| task_of(r, "sign-access")["reads"] = json!(["nowhere"])), ["sign-access: unknown page 'nowhere'"]);
    assert_eq!(broken(|r| task_of(r, "sign-access")["writes"] = json!(["nowhere"])), ["sign-access: unknown page 'nowhere'"]);
    assert_eq!(broken(|r| task_of(r, "sign-access")["stage"] = json!("nowhere")), ["sign-access: unknown stage 'nowhere'"]);
    assert_eq!(
        broken(|r| task_of(r, "sign-access")["lane"] = json!("nowhere")),
        ["sign-access: unknown lane 'nowhere' in stage 'spec'"]
    );
    let cycle = concat!(
        "cycle in needs among: assemble-chip, attn-circuit, attn-layout, bias-circuit, bias-layout, compile-weights, ",
        "cost-schedule, device-data, dft-circuit, dft-layout, elem-circuit, elem-layout, embed-circuit, event-chain, ",
        "fault-sim, finish-gdsii, floorplan, flow-check, foundry-accept, freeze-spec, kv-circuit, lab-argmax, lab-kv, ",
        "lab-link, lab-restore, link-circuit, link-layout, mvm-circuit, mvm-layout, package-plan, pad-ring, ",
        "physics-budget, pick-circuit, pick-plan, pick-process, predict-lock, restore-circuit, restore-layout, ",
        "sign-access, sign-tapeout, survey-prior, timing-circuit, timing-layout, tokenio-layout"
    );
    assert_eq!(broken(|r| task_of(r, "survey-prior")["needs"] = json!(["sign-access"])), [cycle]);
}

#[test]
fn test_dependents_list_feeds_before_users() {
    let bp = load();
    let (stage, lane) = first_stage_and_lane(&bp);
    let mut user = task("user", &stage, &lane, &[]);
    user.uses = vec!["x".into()];
    let mut feed = task("feed", &stage, &lane, &["x"]);
    feed.uses = vec!["x".into()];
    // the user comes first in the file, yet the feed is listed first, and the task that both feeds and uses appears once
    let tasks = [user, task("x", &stage, &lane, &[]), feed];
    let g = Graph::new(&tasks, &bp.stage_order, &IndexMap::new()).unwrap();
    assert_eq!(g.dependents("x"), ["feed", "user"]);
}

#[test]
fn test_extra_uses_given_twice_count_once() {
    let bp = load();
    let (stage, lane) = first_stage_and_lane(&bp);
    let mut lab = task("lab-q24", &stage, &lane, &[]);
    lab.kind = "lab".into();
    lab.dynamic = true;
    let mut tasks = task_list(&bp);
    tasks.push(lab);
    let extra = IndexMap::from([("plan-current".to_string(), vec!["lab-q24".to_string(), "lab-q24".to_string()])]);
    let g = Graph::new(&tasks, &bp.stage_order, &extra).unwrap();
    assert_eq!(g.used_by["lab-q24"].iter().filter(|u| *u == "plan-current").count(), 1);
    assert_eq!(g.uses_of("plan-current").iter().filter(|u| *u == "lab-q24").count(), 1);
}
