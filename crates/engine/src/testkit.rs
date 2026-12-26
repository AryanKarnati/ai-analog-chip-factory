//! What the engine's tests share: a small tool registry, an engine in a temp folder, and ways to drive an order.
#![allow(dead_code)]

use crate::{Engine, Tools};
use factory_core::Result;
use factory_core::blueprint::Blueprint;
use factory_core::contracts::{OrderStatus, Settings, TaskDef};
use factory_core::store::Store;
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

pub const FIRST_SEVEN: [&str; 7] =
    ["trace-ops", "define-evals", "run-reference", "seal-tests", "survey-prior", "set-envelope", "clear-rights"];

/// Stands in for the ToolRegistry: the rules a ruler lock needs, nothing more.
pub struct FakeTools(pub Arc<Blueprint>);

impl Tools for FakeTools {
    fn seed_entries(&self) -> Result<Vec<Value>> {
        let entry = |n: &String| json!({"name": n, "ruler": self.0.is_ruler(n), "builders": self.0.tool_builders(n),
                                        "status": "missing", "path": null, "sha256": null});
        Ok(self.0.tool_names().iter().map(entry).collect())
    }
    fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool {
        !self.0.is_ruler(tool_name) || self.0.tool_builders(tool_name).contains(&task.id)
    }
}

/// `FakeTools` with one tool of the factory's own, whose file has the sha256 in `sha` right now.
pub struct OwnTool {
    pub rest: FakeTools,
    pub name: &'static str,
    pub sha: Arc<std::sync::Mutex<String>>,
}

impl Tools for OwnTool {
    fn seed_entries(&self) -> Result<Vec<Value>> {
        let mut all = self.rest.seed_entries()?;
        for entry in all.iter_mut().filter(|e| e["name"] == self.name) {
            entry["status"] = json!("ready");
            entry["path"] = json!("/factory/assets/tools/own.py");
            entry["sha256"] = json!(*self.sha.lock().unwrap());
        }
        Ok(all)
    }
    fn may_change(&self, task: &TaskDef, tool_name: &str) -> bool {
        self.rest.may_change(task, tool_name)
    }
}

/// An engine in a temp folder that goes away with it. Use it as the engine: `kit.claim(...)`.
pub struct Kit {
    pub eng: Engine,
    pub dir: tempfile::TempDir,
}
impl Deref for Kit {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        &self.eng
    }
}

pub fn eng() -> Kit {
    eng_with(Settings::default())
}
pub fn eng_with(settings: Settings) -> Kit {
    eng_with_tools(settings, |bp| Arc::new(FakeTools(bp)))
}
pub fn eng_with_tools(settings: Settings, tools: impl FnOnce(Arc<Blueprint>) -> Arc<dyn Tools>) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let bp = Arc::new(Blueprint::load(None).unwrap());
    let store = Arc::new(Store::open(&dir.path().join("f.sqlite")).unwrap());
    let runs = dir.path().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let eng = Engine::new(store, bp.clone(), &runs, Some(settings), tools(bp)).unwrap();
    Kit { eng, dir }
}

pub fn new_order(eng: &Engine) -> String {
    eng.place_order(&json!({"model": "tiny test model", "name": "Test order"})).unwrap()
}

/// A fake maker answer: one number `x`, on the first page the task may write. `extra` replaces or adds parts.
pub fn answer(eng: &Engine, oid: &str, tid: &str, value: Value, extra: Value) -> Value {
    let d = eng.task_def(oid, tid).unwrap();
    let page = if d.writes_to("orders") { "orders".to_string() } else { d.writes[0].clone() };
    let mut ans = json!({"summary": format!("{tid} made"), "numbers": [{"name": "x", "value": value, "page": page}],
                         "artifacts": [], "library": [], "requests": [], "tools": [], "journal": [], "decision_needed": null});
    for (k, v) in extra.as_object().into_iter().flatten() {
        ans[k] = v.clone();
    }
    ans
}

/// Posts a fake answer. A task that seals test items hands over two short ones.
pub fn try_post(eng: &Engine, oid: &str, tid: &str, loop_id: &str, value: Value, extra: Value, approach_dir: Option<&Path>) -> Result<()> {
    let mut ans = answer(eng, oid, tid, value, extra);
    let maker = eng.runs_dir.join("fake-maker");
    let mut dir = approach_dir;
    if eng.task_def(oid, tid)?.has_tool("seal-tests") && ans.get("seal").is_none() {
        std::fs::create_dir_all(&maker).unwrap();
        std::fs::write(maker.join("items.json"), r#"["one", "two"]"#).unwrap();
        ans["seal"] = json!([{"file": "items.json"}]);
        dir = Some(&maker);
    }
    eng.post(oid, tid, loop_id, None, &ans, &eng.state(oid, tid)?.claim_inputs, dir, false)
}
pub fn post_with(eng: &Engine, oid: &str, tid: &str, loop_id: &str, value: Value, extra: Value) {
    try_post(eng, oid, tid, loop_id, value, extra, None).unwrap();
}
pub fn post_task(eng: &Engine, oid: &str, tid: &str) {
    post_with(eng, oid, tid, "loop-01", json!(1), json!({}));
}

/// Claims and posts until nothing is ready. Tasks in `hold` are claimed but left on their lease.
pub fn work(eng: &Engine, oid: &str, hold: &[&str]) {
    for _ in 0..500 {
        let Some(tid) = eng.claim(oid, "loop-01").unwrap() else { return };
        if !hold.contains(&tid.as_str()) {
            post_task(eng, oid, &tid);
        }
    }
    panic!("work did not settle");
}

/// Claims until `tid` comes off the ready list. Other tasks claimed on the way stay on their leases.
pub fn take(eng: &Engine, oid: &str, tid: &str) {
    take_as(eng, oid, tid, "loop-01");
}
pub fn take_as(eng: &Engine, oid: &str, tid: &str, loop_id: &str) {
    for _ in 0..500 {
        let got = eng.claim(oid, loop_id).unwrap().unwrap_or_else(|| panic!("{tid} never became ready"));
        if got == tid {
            return;
        }
    }
    panic!("could not take {tid}");
}

/// Works, and signs the person tasks named in `sign`, until nothing moves.
pub fn drive_until(eng: &Engine, oid: &str, sign: &[&str], hold: &[&str]) {
    for _ in 0..200 {
        work(eng, oid, hold);
        let snap = eng.snapshot(oid, 0).unwrap();
        let todo: Vec<String> = snap["waiting"].as_array().unwrap().iter()
            .filter(|w| w["kind"] == "sign" && sign.contains(&w["task"].as_str().unwrap()))
            .map(|w| w["task"].as_str().unwrap().to_string()).collect();
        if todo.is_empty() {
            return;
        }
        for tid in todo {
            eng.sign(oid, &tid, "tester", "", None, None).unwrap();
        }
    }
    panic!("drive did not settle");
}

pub fn messages(eng: &Engine, oid: &str) -> Vec<String> {
    eng.store.events(oid, 0, 100_000, false).unwrap().into_iter().map(|e| e.message).collect()
}
/// Whether a line of the order's log is exactly this text.
pub fn said(eng: &Engine, oid: &str, text: &str) -> bool {
    messages(eng, oid).iter().any(|m| m == text)
}
pub fn order_status(eng: &Engine, oid: &str) -> OrderStatus {
    eng.store.get_order(oid).unwrap().unwrap().status
}
pub fn versions(pairs: &[(&str, i64)]) -> IndexMap<String, i64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}
