//! End to end: a whole order with the real engine, TaskLoop and dry-run backends (DESIGN.md §10 acceptance 3), and a whole
//! live order with a fake `claude` that plays every role (tests/fake_crew.py). No model is called.
//!
//! The dry run: several threads act as maker loops: they claim, run tasks through TaskLoop, and sign the person tasks as
//! they appear. The live order goes through what a dry run skips: the Claude Code backend, the real prompts, tests in the
//! sandbox (when this computer has one), rulers written by checkers, sealed items, council decisions and waits for the
//! agent service.

use crate::factory::{Factory, new_guard};
use crate::loops::{LoopPool, Supervisor};
use crate::taskloop::TaskLoop;
use factory_agents::machine::Machine;
use factory_core::contracts::{AgentConfig, Entry, OrderStatus, Settings, Status};
use factory_core::presets::{order_form, settings_preset};
use factory_core::py;
use factory_core::store::{Find, Store};
use factory_engine::Engine;
use factory_guard::{Guard, Place};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const POOL: i64 = 6;
/// A whole order takes one to three minutes; on a computer that is busy with other work it can take many times that.
const BUDGET: Duration = Duration::from_secs(1200);
/// A starved budget parks the order now and then; a person resumes it.
const PARK_RESUMES: usize = 10;

fn crew() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fake_crew.py").canonicalize().expect("tests/fake_crew.py")
}

/// The Python `find` defaults: the newest version of every key, hidden ones left out.
fn latest_of<'a>(prefix: Option<&'a str>, include_hidden: bool) -> Find<'a> {
    Find { prefix, include_hidden, ..Default::default() }
}

fn finished(eng: &Engine, oid: &str) -> bool {
    eng.snapshot(oid, 0).map(|snap| py::truthy(&snap["finished"])).unwrap_or(false)
}

fn order_status(store: &Store, oid: &str) -> Option<OrderStatus> {
    store.get_order(oid).ok().flatten().map(|o| o.status)
}

/// Signs every person task that waits for a sign-off right now. Another loop may have signed it first.
fn sign_waiting(eng: &Engine, oid: &str) {
    let Ok(snap) = eng.snapshot(oid, 0) else { return };
    for w in snap["waiting"].as_array().into_iter().flatten() {
        if w["kind"] == "sign" {
            if let Some(task) = w["task"].as_str() {
                let _ = eng.sign(oid, task, "e2e", "", None, None);
            }
        }
    }
}

/// One maker loop: takes a ready task, runs it, and signs the person tasks while none is ready.
fn maker_loop(eng: &Engine, task_loop: &TaskLoop, oid: &str, name: &str, deadline: Instant, store: &Store) {
    while Instant::now() < deadline && order_status(store, oid) != Some(OrderStatus::Finished) {
        match eng.claim(oid, name).unwrap() {
            Some(tid) => task_loop.run(oid, &tid, name),
            None => {
                sign_waiting(eng, oid);
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn dry_settings() -> Settings {
    Settings {
        dryrun_speed: 0.001,
        approaches: 1,
        dryrun_request_rate: 0.05,
        pool_size: POOL,
        heartbeat_s: 0.5,
        ..Settings::default()
    }
}

#[test]
fn test_whole_order_finishes_with_dryrun_backends() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let f = Factory::open(&runs, Some(dry_settings()), Machine::here(), Guard::off()).unwrap();
    let (eng, store) = (f.engine.clone(), f.store.clone());
    let task_loop = f.task_loop();
    let oid = eng.place_order(&json!({"model": "tiny test model", "name": "End to end"})).unwrap();

    let deadline = Instant::now() + BUDGET;
    thread::scope(|s| {
        for i in 0..POOL {
            let (eng, task_loop, store, oid) = (&eng, &task_loop, &store, oid.as_str());
            s.spawn(move || maker_loop(eng, task_loop, oid, &format!("loop-{i:02}"), deadline, store));
        }
    });

    let snap = eng.snapshot(&oid, 0).unwrap();
    assert!(py::truthy(&snap["finished"]), "not finished after {BUDGET:?}: {} status={:?} hold={:?}", snap["counts"],
            order_status(&store, &oid), eng.holding(&oid));

    let defs = eng.task_defs(&oid).unwrap();
    for tid in defs.keys() {
        let st = eng.state(&oid, tid).unwrap();
        assert!(st.status == Status::Done && !st.stale, "{tid} is {:?}", st.status);
    }
    let events = store.events(&oid, 0, 1_000_000, false).unwrap();
    let finishes: Vec<_> = events.iter().filter(|e| e.kind == "finish").collect();
    let last = finishes.last().expect("a finish event");
    assert_eq!(last.message, snap["finish_text"].as_str().unwrap_or_default());
    assert!(last.message.starts_with("Dry run finished"), "a dry run must not claim a printable chip");
    assert!(events.iter().any(|e| e.kind == "fail"));
    assert!(events.iter().any(|e| e.kind == "stale"));
    assert!(!store.entries(&oid, "journal", latest_of(None, false)).unwrap().is_empty(), "the journal page is empty");

    for (tid, d) in &defs {
        if d.kind == "make" || d.kind == "lab" {
            assert!(store.latest(&oid, "tests", &format!("{tid}/open")).unwrap().is_some(), "no open test for {tid}");
            assert!(store.latest_with_hidden(&oid, "tests", &format!("{tid}/hidden")).unwrap().is_some(),
                    "no hidden test for {tid}");
        }
    }

    let folders = approach_folders(&runs.join(&oid));
    assert!(!folders.is_empty(), "no maker folders were made");
    let leaks = hidden_leaks(&eng, &store, &oid, &folders);
    assert!(leaks.is_empty(), "hidden canaries or sealed items reached a maker folder: {:?}", &leaks[..leaks.len().min(5)]);
    let decisions: Vec<Entry> = store
        .entries(&oid, "tests", Find { include_hidden: true, all_versions: true, ..Default::default() })
        .unwrap()
        .into_iter()
        .filter(|e| e.key.contains("/decision/"))
        .collect();
    let reruns: Vec<&PathBuf> = folders.iter().filter(|p| p.join("previous").is_dir()).collect();
    assert!(!decisions.is_empty() || !reruns.is_empty(), "no council decision and no rerun happened");

    let mut blocks: Vec<String> =
        store.entries(&oid, "library", latest_of(None, false)).unwrap().into_iter().map(|e| e.key).filter(|k| !k.contains('/')).collect();
    blocks.sort();
    let second = eng.place_order(&json!({"model": "tiny test model", "name": "The next one"})).unwrap();
    let mut second_blocks: Vec<String> =
        store.entries(&second, "library", latest_of(None, false)).unwrap().into_iter().map(|e| e.key).collect();
    second_blocks.sort();
    assert!(!blocks.is_empty() && second_blocks == blocks, "the next order starts with the blocks of this one");
    assert!(eng.claim(&second, "loop-00").unwrap().is_some());
    assert!(folders.iter().any(|p| std::fs::read_to_string(p.join("TASK.md")).is_ok_and(|t| t.contains("RERUN"))),
            "no maker prompt has a RERUN section");
}

/// The maker folders of an order: tasks/<task>/try-N/approach-M.
fn approach_folders(order_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for task in subdirs(&order_dir.join("tasks"), "") {
        for try_dir in subdirs(&task, "try-") {
            out.extend(subdirs(&try_dir, "approach-"));
        }
    }
    out
}

fn subdirs(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix)))
        .collect()
}

/// Every file under `dir`, at any depth.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for path in entries.flatten().map(|e| e.path()) {
        if path.is_dir() {
            out.extend(files_under(&path));
        } else if path.is_file() {
            out.push(path);
        }
    }
    out
}

fn contains(data: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && data.windows(needle.len()).any(|w| w == needle)
}

/// A sealed item as the maker files show it: a string as it is, anything else as `json.dumps` writes it.
fn item_text(item: &Value) -> String {
    item.as_str().map_or_else(|| py::dumps_text(item), str::to_string)
}

/// Maker files that hold a hidden canary, or a hidden sealed item that the open part does not also give out.
/// The folders of the task that wrote the sealed list are left out: that maker made the whole list (§5.5 H).
fn hidden_leaks(eng: &Engine, store: &Store, oid: &str, folders: &[PathBuf]) -> Vec<String> {
    let mut needles: Vec<Vec<u8>> = Vec::new();
    for e in store.entries(oid, "tests", Find { include_hidden: true, all_versions: true, ..Default::default() }).unwrap() {
        if let Some(canary) = e.value["canary"].as_str().filter(|c| e.hidden && !c.is_empty()) {
            needles.push(canary.as_bytes().to_vec());
        }
    }
    let mut shown: HashSet<String> = HashSet::new();
    for folder in folders {
        for path in files_under(folder) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !name.starts_with("sealed-open-") {
                continue;
            }
            let items: Option<Value> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
            shown.extend(items.iter().flat_map(|v| v.as_array().into_iter().flatten()).map(item_text));
        }
    }
    let sealed = eng.sealed_items(oid).unwrap();
    for entry in &sealed {
        for item in entry["items"].as_array().into_iter().flatten() {
            let text = item_text(item);
            if text.chars().count() > 40 && !shown.contains(&text) {
                let ascii = py::dumps(&json!(text));
                needles.push(text.as_bytes().to_vec());
                if let Some(inner) = ascii.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    needles.push(inner.as_bytes().to_vec());
                }
            }
        }
    }
    // a sealing maker wrote the whole list itself
    let sealers: HashSet<String> = sealed.iter().filter_map(|e| e["task"].as_str().map(str::to_string)).collect();
    let mut hits = Vec::new();
    for folder in folders {
        let task = folder.parent().and_then(Path::parent).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
        if task.is_some_and(|t| sealers.contains(&t)) {
            continue;
        }
        for path in files_under(folder) {
            let Ok(data) = std::fs::read(&path) else { continue };
            if needles.iter().any(|n| contains(&data, n)) {
                hits.push(path.display().to_string());
            }
        }
    }
    hits
}

#[test]
fn test_whole_order_with_a_dry_run_cost_reaches_the_cap_and_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let settings = Settings {
        dryrun_speed: 0.001,
        approaches: 1,
        dryrun_request_rate: 0.0,
        pool_size: POOL,
        heartbeat_s: 0.5,
        dryrun_cost_usd: 0.5,
        cap_usd: 1.0,
        ..Settings::default()
    };
    let f = Factory::open(&runs, Some(settings), Machine::here(), Guard::off()).unwrap();
    let (eng, store) = (f.engine.clone(), f.store.clone());
    let task_loop = f.task_loop();
    let oid = eng.place_order(&json!({"model": "tiny test model", "name": "Cap test"})).unwrap();

    let deadline = Instant::now() + BUDGET;
    let mut resumes = 0;
    thread::scope(|s| {
        for i in 0..POOL {
            let (eng, task_loop, store, oid) = (&eng, &task_loop, &store, oid.as_str());
            s.spawn(move || maker_loop(eng, task_loop, oid, &format!("loop-{i:02}"), deadline, store));
        }
        while Instant::now() < deadline && !finished(&eng, &oid) {
            if order_status(&store, &oid) == Some(OrderStatus::Parked) && resumes < PARK_RESUMES {
                eng.set_order_status(&oid, OrderStatus::Running, "Resumed by the test.").unwrap();
                resumes += 1;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });

    let snap = eng.snapshot(&oid, 0).unwrap();
    assert!(py::truthy(&snap["finished"]), "not finished after {BUDGET:?}: {} resumes={resumes}", snap["counts"]);
    let council_records: usize = eng.task_defs(&oid).unwrap().keys().map(|tid| store.council(&oid, Some(tid)).unwrap().len()).sum();
    assert!(council_records > 0, "the spend cap should reach the council");
}

/// The live order's settings: the live preset, with the fake claude as every role's program.
fn live_settings() -> Settings {
    let mut s = settings_preset("live").expect("the live preset");
    s.maker = AgentConfig::new("claude-code", Some("fake"), "maker-family");
    s.checker = AgentConfig::new("claude-code", Some("fake"), "checker-family");
    s.council = (0..3).map(|i| AgentConfig::new("claude-code", Some("fake"), &format!("family-{i}"))).collect();
    s.pool_size = 8;
    s.sandbox = "auto".into();
    s.foundry = "dryrun".into();
    s.dryrun_speed = 0.01;
    s
}

/// The machine of this computer, with the fake claude and its log in the environment. The launchers stay the real ones.
fn fake_machine(log: &Path, away: &Path, forbidden: Option<&Path>) -> Arc<Machine> {
    let here = Machine::here();
    let mut env: BTreeMap<String, String> = here.env.clone();
    env.insert("CLAUDE_CODE_BIN".into(), crew().display().to_string());
    env.insert("FAKE_CREW_LOG".into(), log.display().to_string());
    env.insert("FAKE_CREW_AWAY".into(), away.display().to_string());
    if let Some(db) = forbidden {
        env.insert("FAKE_CREW_FORBIDDEN".into(), db.display().to_string());
    }
    Arc::new(Machine::new(here.root.clone(), here.home.clone(), env))
}

#[test]
fn test_a_live_order_runs_to_the_finish_with_a_fake_crew() {
    let dir = tempfile::tempdir().unwrap();
    let (runs, away, log) = (dir.path().join("runs"), dir.path().join("away"), dir.path().join("log.jsonl"));
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::create_dir_all(&away).unwrap();
    let db = runs.join("factory.sqlite");
    let probe = fake_machine(&log, &away, None);
    let machine = fake_machine(&log, &away, probe.sandbox_available().then_some(db.as_path()));
    let settings = live_settings();
    let f = Factory::open(&runs, Some(settings.clone()), machine.clone(), new_guard(Place::Watch)).unwrap();
    let (eng, store) = (f.engine.clone(), f.store.clone());
    let oid = eng.place_order(&order_form(&json!({"preset": "pilot"})).unwrap()).unwrap();
    eng.set_order_status(&oid, OrderStatus::Running, "").unwrap();
    let pool = LoopPool::new(eng.clone(), f.guard.clone(), Arc::new(f.task_loop()), settings.pool_size);
    let supervisor = Supervisor::new(eng.clone(), Duration::from_millis(200));
    pool.start();
    supervisor.start();

    let end = Instant::now() + BUDGET;
    let mut left_out = false;
    let mut holding_since = None;
    while Instant::now() < end {
        let snap = eng.snapshot(&oid, 1 << 62).unwrap();
        if snap["order"]["status"] != OrderStatus::Running.as_str() {
            break;
        }
        left_out |= !snap["hold"].is_null();
        let gone = snap["counts"]["done"].as_i64().unwrap_or(0) >= 8 && !left_out;
        if gone && std::fs::read_dir(&away).unwrap().next().is_none() {
            // the service goes away for a few calls, until the order waits: a council that loses one seat of three does not
            for i in 0..4 {
                std::fs::write(away.join(i.to_string()), "").unwrap();
            }
        }
        // the first hold takes a minute: a person who presses Start ends it sooner
        if snap["hold"].is_null() {
            holding_since = None;
        } else if holding_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(1) {
            eng.clear_hold(&oid).unwrap();
        }
        for w in snap["waiting"].as_array().into_iter().flatten() {
            if w["kind"] == "sign" {
                if let Some(task) = w["task"].as_str() {
                    let _ = eng.sign(&oid, task, "A tester", "", None, None); // an input went back to rerun: sign later
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    supervisor.stop(Duration::from_secs(5));
    pool.stop(Duration::from_secs(30));

    let snap = eng.snapshot(&oid, 1 << 62).unwrap();
    let trouble: Vec<String> = store
        .events(&oid, 0, 1_000_000, false)
        .unwrap()
        .into_iter()
        .filter(|e| ["error", "council", "order", "hold"].contains(&e.kind.as_str()))
        .map(|e| e.message)
        .collect();
    let trouble = &trouble[trouble.len().saturating_sub(25)..];
    assert_eq!(snap["order"]["status"], OrderStatus::Finished.as_str(), "{} {} {trouble:?}", snap["counts"], snap["order"]["note"]);

    let calls: Vec<Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a log line"))
        .collect();
    let roles: HashSet<&str> = calls.iter().filter_map(|c| c["role"].as_str()).collect();
    assert_eq!(roles, HashSet::from(["maker", "checker", "redteam", "council"]));
    if probe.sandbox_available() {
        // every agent reads its folder, its own temporary files, the lab, the kits and the model, no more
        let mut needs: HashSet<String> = HashSet::new();
        for n in machine.test_needs(Some(&store.get_order(&oid).unwrap().unwrap().form)) {
            needs.insert(n.clone());
            needs.insert(std::fs::canonicalize(&n).map_or(n, |p| p.display().to_string()));
        }
        needs.insert(machine.agent_bin().display().to_string());
        let temps = std::fs::canonicalize(std::env::temp_dir()).unwrap().join("factory-agents").display().to_string();
        let mut own: Vec<Vec<String>> = Vec::new(); // of each call: what it may read under the folder of temporary files
        let reads: HashSet<(String, Vec<String>)> = calls
            .iter()
            .filter(|c| !c["reads"].as_array().is_some_and(|a| a.is_empty()))
            .map(|c| {
                let mut list: Vec<String> = match c["reads"].as_array() {
                    Some(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                    None => vec!["no limit".into()],
                };
                own.push(list.extract_if(.., |path| path.starts_with(&temps)).collect());
                list.sort();
                (c["role"].as_str().unwrap_or_default().to_string(), list)
            })
            .collect();
        let mut want_list: Vec<String> = needs.into_iter().collect();
        want_list.sort();
        let want: HashSet<(String, Vec<String>)> =
            ["maker", "checker", "redteam"].iter().map(|r| (r.to_string(), want_list.clone())).collect();
        assert!(!want_list.is_empty() && reads == want, "{reads:?}");
        assert!(own.iter().all(|paths| paths.len() == 1), "{own:?}");
        assert_eq!(own.iter().collect::<HashSet<_>>().len(), own.len(), "no two calls share a folder");
    }
    // a wrong first try is caught, journaled as a case, and put right
    let wrong: HashSet<&str> = calls.iter().filter(|c| py::truthy(&c["wrong"])).filter_map(|c| c["task"].as_str()).collect();
    assert!(!wrong.is_empty());
    for t in &wrong {
        assert!(!store.entries(&oid, "tests", latest_of(Some(&format!("{t}/case/")), false)).unwrap().is_empty());
    }
    // a rerun tests the earlier result first, and most of these made-up results still hold: no maker for those
    let again = store.attempts(&oid, None).unwrap();
    let passes = again.iter().filter(|a| a.role == "recheck" && a.outcome == "pass").count();
    assert!(passes >= 5);
    // every tool an agent's task lists is there now, each ruler written by the checker of a task that lists it (the
    // outside task's tools are the foundry step's own work)
    let defs = eng.task_defs(&oid).unwrap();
    let mut names: Vec<&String> = defs.values().filter(|d| d.kind == "make" || d.kind == "lab").flat_map(|d| &d.tools).collect();
    names.sort();
    names.dedup();
    for name in names {
        let value = store.latest(&oid, "tools", name).unwrap().expect("a tool entry").value;
        assert_eq!(value["status"], "ready", "{name}");
        if let Some(writer) = value["written_for"].as_str().filter(|w| !w.is_empty()) {
            assert!(eng.task_def(&oid, writer).unwrap().tools.contains(name));
        }
    }
    // a task that reads the library finds every block's files, also blocks from tasks it does not depend on
    let mut found: BTreeMap<&str, Vec<bool>> = BTreeMap::new();
    for c in &calls {
        let blocks: Vec<bool> = c["blocks"].as_array().into_iter().flatten().map(py::truthy).collect();
        if let (false, Some(task)) = (blocks.is_empty(), c["task"].as_str()) {
            found.insert(task, blocks);
        }
    }
    assert!(found.values().all(|b| b.iter().all(|&x| x)) && found.len() >= 5);
    // the waits counted no try, and the order went on by itself
    let held = store.events(&oid, 0, 1_000_000, false).unwrap().iter().filter(|e| e.kind == "hold").count();
    let untaken = std::fs::read_dir(&away).unwrap().count();
    assert!(held > 0 && untaken == 0, "held {held} times, {untaken} notes untaken: {trouble:?}");
    let limit: Vec<_> = again.iter().filter(|a| a.summary.contains("usage limit")).collect();
    assert!(limit.iter().all(|a| a.outcome == "expired"), "{limit:?}");
    assert!(again.iter().any(|a| a.outcome == "expired"));
    // nothing that is sealed or hidden is in a maker's folder or on a page
    let sealed: Vec<String> = eng.sealed_items(&oid).unwrap().iter().flat_map(|s| s["items"].as_array().into_iter().flatten()).map(item_text).collect();
    assert_eq!(sealed.len(), 15);
    let canaries: Vec<String> = store
        .entries(&oid, "tests", latest_of(None, true))
        .unwrap()
        .iter()
        .filter_map(|e| e.value["canary"].as_str().map(str::to_string))
        .collect();
    assert!(!canaries.is_empty());
    let order_dir = runs.join(&oid);
    for p in files_under(&order_dir) {
        let rel = p.strip_prefix(&order_dir).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        if rel.starts_with("tasks/seal-tests/") {
            continue; // the maker of the items wrote them all
        }
        let data = std::fs::read(&p).unwrap_or_default();
        assert!(!sealed.iter().any(|s| contains(&data, s.as_bytes())), "{rel}");
        assert!(!canaries.iter().any(|c| contains(&data, c.as_bytes())), "{rel}");
    }
    // the bundle went out whole, and the server's API shows nothing sealed
    let signature = store.latest(&oid, "orders", "sign-tapeout/signature").unwrap().expect("a signature").value;
    assert_eq!(signature["signer"], "A tester");
    assert!(py::truthy(&signature["files"]));
}
