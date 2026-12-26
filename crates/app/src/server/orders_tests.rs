//! Orders: placing, changing, starting and pausing them, their settings, their snapshot, the bundle and the preflight.

use super::zip_folder;
use chrono::{Datelike, Timelike};
use crate::server::testkit::{Site, quiet_site, site, site_with};
use crate::factory::Factory;
use factory_agents::machine::Machine;
use factory_core::contracts::OrderStatus;
use factory_core::presets::order_form;
use factory_core::store::{OrderUpdate, Put};
use factory_core::util::now;
use factory_guard::Guard;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const NO_BUNDLE: &str = "There is no bundle yet. It is made after the tapeout signature.";

/// A computer whose only program is a fake ngspice: each time it is asked for its version, a line goes into the file
/// `calls.txt` of `dir`, and it answers `reply` (a shell line).
fn fake_computer(dir: &Path, reply: &str) -> (Arc<Machine>, PathBuf) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = dir.join("calls.txt");
    write_program(&bin, &calls, reply);
    let env = BTreeMap::from([("PATH".to_string(), bin.display().to_string())]);
    (Arc::new(Machine::new(dir, dir, env)), calls)
}

fn write_program(bin: &Path, calls: &Path, reply: &str) {
    let program = bin.join("ngspice");
    std::fs::write(&program, format!("#!/bin/sh\necho call >> '{}'\n{reply}\n", calls.display())).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn calls_made(calls: &Path) -> usize {
    std::fs::read_to_string(calls).map_or(0, |text| text.lines().count())
}

/// Waits (up to 5 s) until the fake program has been asked at least `at_least` times.
fn wait_for_calls(calls: &Path, at_least: usize) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if calls_made(calls) >= at_least {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn count_of(value: &Value) -> usize {
    value.as_array().map(Vec::len).or_else(|| value.as_object().map(|o| o.len())).unwrap_or(0)
}

fn order_url(oid: &str) -> String {
    format!("/api/orders/{oid}")
}

#[test]
fn test_place_order_list_and_get() {
    let site = site();
    let r = site.post("/api/orders", json!({"preset": "pilot", "name": "Test order"}));
    assert_eq!(r.status, 200, "{}", r.text());
    let oid = r.json()["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(oid, "order-1");

    let listed = site.get("/api/orders").json();
    assert_eq!(count_of(&listed), 1);
    assert_eq!((listed[0]["id"].as_str(), listed[0]["tasks"].as_i64()), (Some(oid.as_str()), Some(65)));
    assert_eq!(listed[0]["counts"]["ready"], 7);

    let detail = site.get(&order_url(&oid)).json();
    assert_eq!(detail["status"], "running");
    assert_eq!(detail["form"]["preset"], "pilot");
    assert_eq!(detail["form"]["process_candidates"], json!(["IHP SG13G2 (open PDK)"]));
    assert_eq!(detail["settings"]["p5_ok"], true);
}

#[test]
fn test_bad_preset_is_refused() {
    let r = site().post("/api/orders", json!({"preset": "nope"}));
    assert_eq!(r.status, 400);
    assert!(r.detail().contains("nope"));
}

#[test]
fn test_snapshot_shape() {
    let site = site();
    let oid = site.order();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    assert_eq!(count_of(&snap["tasks"]), 65);
    assert_eq!(count_of(&snap["ready"]), 7);
    assert_eq!(snap["counts"]["ready"], 7);
    for key in ["order", "counts", "tasks", "ready", "leases", "waiting", "events", "last_event", "spent_usd", "p5_ok",
                "finished", "running"] {
        assert!(snap.get(key).is_some(), "no {key}");
    }
    assert!(count_of(&snap["events"]) > 0, "placing an order logs events");
    let later = site.get(&format!("/api/orders/{oid}/snapshot?after={}", snap["last_event"])).json();
    assert_eq!(count_of(&later["events"]), 0);
}

#[test]
fn test_spec_and_task_list() {
    let site = site();
    let oid = site.order();
    let spec = site.get(&format!("/api/orders/{oid}/spec")).json();
    assert_eq!(count_of(&spec["tasks"]), 65);
    assert!(spec["tasks"].as_array().is_some_and(|tasks| tasks.iter().all(|t| t.get("state").is_some())));
    let rows = site.get(&format!("/api/orders/{oid}/tasks")).json();
    assert_eq!(count_of(&rows), 65);
    assert!(rows[0].get("def").is_some() && rows[0].get("state").is_some());
}

#[test]
fn test_startup_recovers_leases_and_shutdown_stops_the_pool() {
    let site = quiet_site(None, Machine::here(), &[]);
    let oid = site.order();
    // a loop took a task, and then the factory was cut off: the lease is still written down
    let task = site.eng().claim(&oid, "loop-1").unwrap().unwrap_or_default();
    assert!(site.eng().state(&oid, &task).unwrap().lease.is_some());
    site.app.start(false).unwrap();
    assert!(site.eng().state(&oid, &task).unwrap().lease.is_none());
    site.app.start(true).unwrap();
    site.app.stop();
    assert!(site.app.pool.status().is_empty(), "the loops have stopped");
}

#[test]
fn test_start_pause_resume() {
    let site = site();
    let oid = site.order();
    let status = |path: &str| site.poke(&format!("/api/orders/{oid}/{path}")).json()["status"].clone();
    assert_eq!(status("pause"), "paused");
    assert_eq!(status("pause"), "paused");
    assert_eq!(status("start"), "running");
    assert_eq!(status("start"), "running");
    assert_eq!(status("pause"), "paused");
    assert_eq!(status("resume"), "running");
    for action in ["start", "pause", "resume"] {
        assert_eq!(site.poke(&format!("/api/orders/order-99/{action}")).status, 404, "{action}");
    }
}

#[test]
fn test_order_and_snapshot_show_the_total_spend() {
    let site = site();
    let oid = site.order();
    site.eng().add_spend(&oid, "trace-ops", 2.25, true).unwrap();
    assert_eq!(site.get(&order_url(&oid)).json()["spent_usd"], 2.25);
    assert_eq!(site.get(&format!("/api/orders/{oid}/snapshot")).json()["spent_usd"], 2.25);
}

#[test]
fn test_order_settings_merge_into_the_order_only() {
    let site = site();
    let oid = site.order();
    let r = site.put(&format!("/api/orders/{oid}/settings"), json!({"order_cap_usd": 12.5}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["order_cap_usd"], 12.5);
    assert!(r.json().get("note").is_some());
    assert_eq!(site.eng().order_settings(&oid).unwrap().order_cap_usd, 12.5);
    assert_eq!(site.eng().settings().order_cap_usd, 0.0);
}

#[test]
fn test_order_settings_checks_and_409() {
    let site = site();
    let oid = site.order();
    let url = format!("/api/orders/{oid}/settings");
    let r = site.put(&url, json!({"order_cap_usd": -1}));
    assert!(r.status == 422 && r.detail().ends_with('.'), "{}", r.text());
    assert_eq!(site.put(&url, json!({"order_cap_usd": "lots"})).status, 422);
    assert_eq!(site.put(&url, json!({"pool_size": 0})).status, 422);

    site.store()
        .update_order(&oid, OrderUpdate { status: Some(OrderStatus::Finished), ..OrderUpdate::default() })
        .unwrap();
    let r = site.put(&url, json!({"cap_usd": 2}));
    assert_eq!(r.status, 409, "{}", r.text());
    assert!(!r.detail().is_empty());
    assert_eq!(site.put("/api/orders/order-99/settings", json!({})).status, 404);
}

#[test]
fn test_order_settings_that_cannot_be_read_are_refused() {
    let site = site();
    let oid = site.order();
    let url = format!("/api/orders/{oid}/settings");
    let r = site.put(&url, json!({"autostart": null}));
    assert_eq!((r.status, r.detail().as_str()), (422, "autostart must be true or false."));
    let r = site.put(&url, json!({"maker": {"type": "dryrun", "model": 5}}));
    assert_eq!((r.status, r.detail().as_str()), (422, "maker.model must be text or nothing."));
    let r = site.put(&url, json!({"council": null}));
    assert_eq!((r.status, r.detail().as_str()), (422, "council must be a list of seats."));
    let order = site.eng().order_settings(&oid).unwrap();
    assert_eq!((order.autostart, order.maker.kind.as_str(), order.council.len()), (true, "dryrun", 3));
}

#[test]
fn test_order_view_has_live_and_hold() {
    let site = site();
    let oid = site.order();
    site.eng().hold(&oid, "trace-ops", "loop-1", "The service is busy.", Some(now() + 3600.0)).unwrap();
    let body = site.get(&order_url(&oid)).json();
    assert_eq!(body["live"], false);
    assert_eq!(body["hold"]["reason"], "The service is busy.");
}

#[test]
fn test_snapshot_carries_the_order_cap() {
    let site = site();
    let oid = site.order();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    assert_eq!((snap["order_cap_usd"].as_f64(), snap["hold"].is_null()), (Some(0.0), true));
}

#[test]
fn test_retry_clears_the_hold() {
    let site = site();
    let oid = site.order();
    site.eng().hold(&oid, "trace-ops", "loop-1", "The service is busy.", Some(now() + 3600.0)).unwrap();
    assert_eq!(site.poke(&format!("/api/orders/{oid}/retry")).json(), json!({"ok": true}));
    assert!(site.eng().holding(&oid).is_none());
    assert_eq!(site.poke("/api/orders/order-99/retry").status, 404);
}

#[test]
fn test_bundle_is_the_newest_and_has_no_symlinks() {
    let site = site();
    let oid = site.order();
    let r = site.get(&format!("/api/orders/{oid}/bundle"));
    assert_eq!((r.status, r.detail().as_str()), (404, NO_BUNDLE));

    let base = site.runs.join(&oid).join("tasks").join("foundry-accept");
    let (old, new) = (base.join("bundle-2"), base.join("bundle-10"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(new.join("sub")).unwrap();
    std::fs::write(old.join("chip.gds"), "old").unwrap();
    std::fs::write(new.join("chip.gds"), "new").unwrap();
    std::fs::write(new.join("sub").join("report.txt"), "report").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "outside the runs folder").unwrap();
    symlink(&secret, new.join("link.txt")).unwrap();
    symlink(outside.path(), new.join("linkdir")).unwrap();

    let r = site.get(&format!("/api/orders/{oid}/bundle"));
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), "application/zip");
    assert!(r.header("content-disposition").contains(&format!("filename=\"{oid}-bundle.zip\"")));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(r.body.clone())).unwrap();
    let mut names: Vec<String> = zip.file_names().filter_map(|n| n.ok().map(|n| n.to_string())).collect();
    names.sort();
    assert_eq!(names, ["chip.gds", "sub/report.txt"]);
    let mut text = String::new();
    zip.by_name("chip.gds").unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "new");
}

#[test]
fn test_preflight_with_and_without_an_order() {
    let site = site();
    let oid = site.order();
    let body = site.get("/api/preflight").json();
    let items = body["items"].as_array().cloned().unwrap_or_default();
    let all_ok = items.iter().all(|i| i["ok"].as_bool() == Some(true));
    assert_eq!(body["ready"].as_bool(), Some(all_ok));
    assert_eq!(site.get(&format!("/api/preflight?order={oid}")).status, 200);
    assert_eq!(site.get("/api/preflight?order=order-99").status, 404);
}

#[test]
fn test_change_the_order_answers_the_changed_fields() {
    let site = site();
    let oid = site.order();
    let form = json!({"preset": "pilot", "name": "Test order", "targets": {"tokens_per_s": 5000}});
    let r = site.put(&format!("/api/orders/{oid}/form"), form.clone());
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["ok"], true);
    assert!(r.json()["changed"].as_array().is_some_and(|c| c.contains(&json!("targets.tokens_per_s"))));
    assert_eq!(site.put(&format!("/api/orders/{oid}/form"), form).json(), json!({"ok": true, "changed": []}));
}

#[test]
fn test_change_the_order_with_a_bad_form_is_400_and_an_engine_refusal_409() {
    let site = site();
    let oid = site.order();
    let bad = site.put(&format!("/api/orders/{oid}/form"), json!({"preset": "nope"}));
    assert!(bad.status == 400 && bad.detail().contains("nope"), "{}", bad.text());

    site.store()
        .update_order(&oid, OrderUpdate { status: Some(OrderStatus::Finished), ..OrderUpdate::default() })
        .unwrap();
    let r = site.put(&format!("/api/orders/{oid}/form"), json!({"preset": "pilot", "name": "Test order"}));
    assert_eq!(r.status, 409, "{}", r.text());
    assert!(!r.detail().is_empty());
}

#[test]
fn test_starting_an_order_checks_this_computer_once_and_a_failure_never_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    let (machine, calls) = fake_computer(dir.path(), "echo 'ngspice-42 : Circuit level simulation'");
    let site: Site = site_with(None, machine, &[]);
    let oid = site.order();
    let pause = format!("/api/orders/{oid}/pause");
    let start = format!("/api/orders/{oid}/start");

    assert_eq!(site.poke(&pause).status, 200);
    let before = calls_made(&calls);
    assert_eq!(site.poke(&start).status, 200);
    assert!(wait_for_calls(&calls, before + 1));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(calls_made(&calls), before + 1);

    let before = calls_made(&calls);
    assert_eq!(site.poke(&format!("/api/orders/{oid}/resume")).status, 200);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(calls_made(&calls), before, "already running: nothing starts");

    write_program(&dir.path().join("bin"), &calls, "exit 1");
    assert_eq!(site.poke(&pause).status, 200);
    let before = calls_made(&calls);
    let r = site.poke(&start);
    assert_eq!((r.status, r.json()["status"].as_str()), (200, Some("running")));
    assert!(wait_for_calls(&calls, before + 1));
}

#[test]
fn test_a_restarted_server_checks_this_computer_for_running_orders_only() {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let (machine, calls) = fake_computer(dir.path(), "echo 'ngspice-43'");
    let form = |name: &str| order_form(&json!({"preset": "pilot", "name": name})).unwrap();

    let first = crate::server::App::new(Factory::open(&runs, None, machine.clone(), Guard::off()).unwrap(), &[]);
    first.start(false).unwrap();
    let running = first.factory.engine.place_order(&form("a")).unwrap();
    let waiting = first.factory.engine.place_order(&form("b")).unwrap();
    first.factory.engine.set_order_status(&waiting, OrderStatus::Paused, "").unwrap();
    drop(first);

    let before = calls_made(&calls);
    let second = crate::server::App::new(Factory::open(&runs, None, machine, Guard::off()).unwrap(), &[]);
    second.start(false).unwrap();
    let stored = |oid: &str| second.factory.store.latest(oid, "tools", "machine/versions").unwrap().is_some();
    let until = Instant::now() + Duration::from_secs(5);
    while !stored(&running) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(stored(&running));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(calls_made(&calls), before + 1);
    assert!(!stored(&waiting));
}

#[test]
fn test_a_server_that_was_updated_brings_its_new_rulers_into_the_orders_when_they_run() {
    // F31: a running order gets them before its loops start, a paused one when somebody presses Start
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let (machine, _) = fake_computer(dir.path(), "echo 'ngspice-43'");
    let form = |name: &str| order_form(&json!({"preset": "pilot", "name": name})).unwrap();
    let first = crate::server::App::new(Factory::open(&runs, None, machine.clone(), Guard::off()).unwrap(), &[]);
    first.start(false).unwrap();
    let ids = ["a", "b"].map(|name| first.factory.engine.place_order(&form(name)).unwrap());
    first.factory.engine.set_order_status(&ids[1], OrderStatus::Paused, "").unwrap();
    let mut ruler = first.factory.store.latest(&ids[0], "tools", "check-rules").unwrap().unwrap().value;
    let new = ruler["sha256"].clone();
    ruler["sha256"] = json!("0".repeat(64)); // as it was before the update
    for id in &ids {
        first.factory.store.put_entry(id, "tools", "check-rules", &ruler, Put::by("factory")).unwrap();
    }
    drop(first);

    let second = crate::server::App::new(Factory::open(&runs, None, machine, Guard::off()).unwrap(), &[]);
    second.start(false).unwrap();
    let locked = |id: &str| second.factory.store.latest(id, "tools", "check-rules").unwrap().unwrap().value["sha256"].clone();
    assert_eq!((locked(&ids[0]), locked(&ids[1])), (new.clone(), ruler["sha256"].clone()));
    second.factory.start_order(&ids[1]).unwrap();
    assert_eq!(locked(&ids[1]), new);
}

#[test]
fn test_the_snapshot_says_how_it_finished_and_what_each_stage_spent() {
    let site = site();
    let oid = site.order();
    let snap = site.get(&format!("/api/orders/{oid}/snapshot")).json();
    assert!(snap["finish_text"].is_null());
    assert_eq!(snap["live"], false);
    let stage = snap["stages"].as_object().and_then(|stages| stages.values().next()).cloned().unwrap_or(Value::Null);
    let mut keys: Vec<&str> = stage.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(keys, ["cap", "spent"]);
}

#[test]
fn test_the_snapshot_asks_for_a_whole_number_position() {
    let site = site();
    let oid = site.order();
    let r = site.get(&format!("/api/orders/{oid}/snapshot?after=soon"));
    assert_eq!(r.status, 422);
    assert_eq!(r.detail(), "The parameter after must be a whole number.");
    assert_eq!(site.get(&format!("/api/orders/{oid}/snapshot?after=4611686018427387904")).status, 200);
}

#[test]
fn test_an_order_form_that_is_not_an_object_is_422() {
    let site = site();
    let r = site.post("/api/orders", json!("pilot"));
    assert_eq!((r.status, r.detail().as_str()), (422, "The request must hold one JSON object."));
    let oid = site.order();
    let r = site.put(&format!("/api/orders/{oid}/form"), json!(null));
    assert_eq!(r.status, 422);
}

#[test]
fn test_a_nan_or_infinity_in_an_order_or_the_settings_is_400_with_a_sentence() {
    let site = site();
    let oid = site.order();
    let sentence = "A number in the request is NaN or Infinity, which is not allowed.";
    let bodies = [r#"{"preset": "pilot", "budget_usd": NaN}"#, r#"{"budget_usd": Infinity}"#, r#"{"budget_usd": -Infinity}"#];
    for body in bodies {
        let r = site.send_text("POST", "/api/orders", body);
        assert_eq!((r.status, r.detail().as_str()), (400, sentence), "{body}");
        let r = site.send_text("PUT", &format!("/api/orders/{oid}/form"), body);
        assert_eq!((r.status, r.detail().as_str()), (400, sentence), "{body}");
        let r = site.send_text("PUT", &format!("/api/orders/{oid}/settings"), body);
        assert_eq!((r.status, r.detail().as_str()), (400, sentence), "{body}");
    }
    let r = site.send_text("PUT", "/api/settings", r#"{"cap_usd": 1e400}"#);
    assert_eq!((r.status, r.detail().as_str()), (400, sentence));
    let r = site.send_text("POST", "/api/orders", r#"{"preset": "pilot", "name": "NaN and Infinity in a text"}"#);
    assert_eq!(r.status, 200, "{}", r.text());
    let made = r.json()["id"].as_str().unwrap_or_default().to_string();
    assert_eq!(site.get(&format!("/api/orders/{made}")).json()["name"], "NaN and Infinity in a text");
}

#[test]
fn test_a_body_over_32_mb_is_413_with_a_sentence_and_3_mb_is_read() {
    let site = site();
    let big = format!(r#"{{"note": "{}"}}"#, "a".repeat(3 << 20));
    let r = site.send_text("PUT", "/api/settings", &big);
    assert_eq!(r.status, 200, "{}", r.text());
    let huge = format!(r#"{{"note": "{}"}}"#, "a".repeat(33 << 20));
    let r = site.send_text("PUT", "/api/settings", &huge);
    assert_eq!((r.status, r.detail().as_str()), (413, "The request is larger than 32 MB."), "{}", r.text());
    assert_eq!(r.json().as_object().map(|o| o.len()), Some(1));
}

#[test]
fn test_each_file_of_the_bundle_keeps_its_time_and_its_permission_bits() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("bundle-1");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    let (private, program) = (folder.join("chip.gds"), folder.join("sub").join("run.sh"));
    std::fs::write(&private, "gds").unwrap();
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    std::fs::File::options().write(true).open(&private).unwrap().set_modified(when).unwrap();

    let dest = dir.path().join("out.zip");
    zip_folder(&folder, &dest).unwrap();
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
    let entry = zip.by_name("chip.gds").unwrap();
    assert_eq!(entry.unix_mode().map(|m| m & 0o777), Some(0o600));
    let local: chrono::DateTime<chrono::Local> = when.into();
    let stored = entry.last_modified().unwrap();
    let got = (stored.year(), stored.month(), stored.day(), stored.hour(), stored.minute(), stored.second());
    let want = (
        local.year() as u16,
        local.month() as u8,
        local.day() as u8,
        local.hour() as u8,
        local.minute() as u8,
        local.second() as u8,
    );
    assert_eq!(got, want);
    drop(entry);
    let entry = zip.by_name("sub/run.sh").unwrap();
    assert_eq!(entry.unix_mode().map(|m| m & 0o777), Some(0o755));
}

