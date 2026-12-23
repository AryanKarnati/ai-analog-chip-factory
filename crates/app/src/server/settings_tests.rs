//! The settings, health, the memory and the blueprint.

use crate::server::testkit::{quiet_site, site, site_with};
use factory_agents::machine::Machine;
use factory_core::py;
use serde_json::{Value, json};
use std::time::Duration;

const MEMORY_SAY: &str = "The memory limits must be 0 (worked out from this computer) or at least 0.5 GB.";

#[test]
fn test_health_has_programs_and_pdks() {
    let body = site().get("/api/health").json();
    assert_eq!(body["ok"], true);
    assert!(body.get("programs").is_some() && body.get("pdks").is_some());
}

#[test]
fn test_health_has_the_sandbox_block() {
    let h = site().get("/api/health").json();
    let mut keys: Vec<&str> = h["sandbox"].as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(keys, ["available", "bwrap", "socat"]);
    let sandbox = &h["sandbox"];
    assert_eq!(sandbox["available"].as_bool(), Some(py::truthy(&sandbox["bwrap"]) && py::truthy(&sandbox["socat"])));
}

#[test]
fn test_settings_get_put_and_presets() {
    let site = site();
    let s = site.get("/api/settings").json();
    assert_eq!((s["pool_size"].as_i64(), s["p5_ok"].as_bool()), (Some(10), Some(true)));

    let body = json!({"pool_size": 3, "maker": {"type": "dryrun", "family": "fam-a"},
                      "checker": {"type": "dryrun", "family": "fam-a"}});
    let r = site.put("/api/settings", body);
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.json();
    assert!(body["note"].as_str().is_some_and(|n| n.contains("orders placed from now on")));
    assert_eq!(body["pool_size"], 3);
    assert_eq!(body["p5_ok"], false);
    assert_eq!(site.eng().settings().pool_size, 3);

    assert_eq!(site.put("/api/settings", json!({"pool_size": 0})).status, 422);

    let live = site.poke("/api/settings/preset/live").json();
    assert_eq!((live["pool_size"].as_i64(), live["maker"]["type"].as_str()), (Some(3), Some("claude-code")));
    let dry = site.poke("/api/settings/preset/dryrun").json();
    assert_eq!((dry["pool_size"].as_i64(), dry["maker"]["type"].as_str()), (Some(10), Some("dryrun")));
    assert_eq!(site.poke("/api/settings/preset/moon").status, 404);
}

#[test]
fn test_blueprint_and_settings_shape() {
    let bp = site().get("/api/blueprint").json();
    assert_eq!(bp["tasks"].as_array().map(Vec::len), Some(65));
}

#[test]
fn test_settings_refusals_are_422_with_a_sentence() {
    let site = site();
    let cases = [
        (json!({"maker": {"type": "telepathy", "family": "x"}}), "telepathy"),
        (json!({"checker": {"type": "carrier-pigeon", "family": "x"}}), "carrier-pigeon"),
        (json!({"council": [{"type": "magic", "family": "x"}]}), "magic"),
        (json!({"foundry": "courier"}), "courier"),
        (json!({"sandbox": "maybe"}), "maybe"),
        (json!({"pool_size": 0}), "from 1 to 32"),
        (json!({"pool_size": 33}), "from 1 to 32"),
    ];
    for (body, phrase) in cases {
        let r = site.put("/api/settings", body.clone());
        assert_eq!(r.status, 422, "{body}");
        let detail = r.detail();
        assert!(detail.contains(phrase), "{detail}");
        assert!(detail.ends_with('.'), "{detail}");
    }
}

#[test]
fn test_settings_accept_the_edges() {
    let site = site();
    assert_eq!(site.put("/api/settings", json!({"pool_size": 1, "sandbox": "required"})).status, 200);
    let r = site.put("/api/settings", json!({"pool_size": 32, "sandbox": "off", "foundry": "manual"}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["pool_size"].as_i64(), r.json()["sandbox"].as_str()), (Some(32), Some("off")));
}

#[test]
fn test_settings_count_the_families_of_the_council() {
    let site = site();
    assert_eq!(site.get("/api/settings").json()["council_families"], 3);
    let body = json!({"council": [{"type": "dryrun", "family": "x"}, {"type": "dryrun", "family": "x"}]});
    assert_eq!(site.put("/api/settings", body).json()["council_families"], 1);
}

#[test]
fn test_global_settings_check_order_cap() {
    let site = site();
    assert_eq!(site.put("/api/settings", json!({"order_cap_usd": 50})).status, 200);
    let r = site.put("/api/settings", json!({"order_cap_usd": -3}));
    assert_eq!(r.status, 422);
    assert!(r.detail().contains("spend limit"));
}

#[test]
fn test_settings_are_read_the_way_python_reads_them() {
    let site = site();
    let r = site.put("/api/settings", json!({"pool_size": "3", "approaches": 2.7, "cap_usd": "7"}));
    assert_eq!(r.status, 200, "{}", r.text());
    let s = site.eng().settings();
    assert_eq!((s.pool_size, s.approaches, s.cap_usd), (3, 2, 7.0));
    let r = site.put("/api/settings", json!({"approaches": "many"}));
    assert_eq!(r.status, 422);
    assert_eq!(r.detail(), "approaches must be a whole number.");
    assert_eq!(site.put("/api/settings", json!({"max_tries": 0})).status, 422);
}

#[test]
fn test_the_memory_limits_are_0_or_at_least_half_a_gb() {
    let site = site();
    for key in ["memory_limit_gb", "agent_memory_gb"] {
        for bad in [json!(0.3), json!(-1), json!("lots")] {
            let r = site.put("/api/settings", json!({key: bad}));
            assert_eq!((r.status, r.detail().as_str()), (422, MEMORY_SAY), "{key} {bad}");
        }
        for good in [json!(0), json!(0.5), json!(2)] {
            assert_eq!(site.put("/api/settings", json!({key: good})).status, 200, "{key} {good}");
        }
    }
}

#[test]
fn test_one_agent_cannot_have_more_memory_than_all_agents() {
    let site = site();
    let r = site.put("/api/settings", json!({"memory_limit_gb": 4, "agent_memory_gb": 6}));
    assert_eq!(r.status, 422);
    assert_eq!(r.detail(), "The memory of one agent can't be more than the memory of all agents together.");
    assert_eq!(site.put("/api/settings", json!({"memory_limit_gb": 4, "agent_memory_gb": 3})).status, 200);
    assert_eq!(site.put("/api/settings", json!({"memory_limit_gb": 0, "agent_memory_gb": 6})).status, 200);
}

#[test]
fn test_approaches_in_turn_is_true_or_false() {
    let site = site();
    let r = site.put("/api/settings", json!({"approaches_in_turn": "yes"}));
    assert_eq!(r.status, 422);
    assert_eq!(r.detail(), "Say whether approaches are made one after another (true or false).");
    let r = site.put("/api/settings", json!({"approaches_in_turn": true}));
    assert_eq!((r.status, r.json()["approaches_in_turn"].as_bool()), (200, Some(true)));
}

#[test]
fn test_memory_route_answers_the_guard_status() {
    let body = site_with(None, Machine::here(), &[]).get("/api/memory").json();
    assert!(body.is_object() && body.get("mode").is_some(), "{body}");
}

#[test]
fn test_a_body_that_is_not_an_object_is_422() {
    let site = site();
    for body in [json!([1, 2]), json!("text"), json!(7), Value::Null] {
        let r = site.put("/api/settings", body.clone());
        assert_eq!((r.status, r.detail().as_str()), (422, "The request must hold one JSON object."), "{body}");
    }
    assert_eq!(site.send("PUT", "/api/settings", &[], None).status, 422);
    let r = site.post("/api/orders", json!([1]));
    assert_eq!((r.status, r.detail().as_str()), (422, "The request must hold one JSON object."));
}

#[test]
fn test_a_setting_that_cannot_be_read_is_refused_and_nothing_changes() {
    let site = site();
    let cases = [
        (json!({"autostart": null}), "autostart must be true or false."),
        (json!({"autostart": 0}), "autostart must be true or false."),
        (json!({"council": null}), "council must be a list of seats."),
        (json!({"council": "abc"}), "A council member uses an agent type that is not known: None. The agent types are: dryrun, claude-code, command."),
        (json!({"maker": {"type": "claude-code", "model": 5}}), "maker.model must be text or nothing."),
        (json!({"checker": {"type": "dryrun", "family": 3}}), "checker.family must be text."),
        (json!({"maker": {"type": "dryrun", "effort": 4}}), "maker.effort must be text or nothing."),
        (json!({"council": [{"type": "dryrun", "family": "x", "command": "ls"}]}), "council.command must be a list of text or nothing."),
        (json!({"lease_ttl_s": "soon"}), "lease_ttl_s must be a number."),
        (json!({"lease_ttl_s": true}), "lease_ttl_s must be a number."),
        (json!({"heartbeat_s": null}), "heartbeat_s must be a number."),
        (json!({"dryrun_seed": "x"}), "dryrun_seed must be a whole number."),
        (json!({"dryrun_seed": true}), "dryrun_seed must be a whole number."),
        (json!({"sandbox_domains": "example.com"}), "sandbox_domains must be a list of text."),
        (json!({"sandbox_domains": [1]}), "sandbox_domains must be a list of text."),
    ];
    for (body, sentence) in cases {
        let r = site.put("/api/settings", body.clone());
        assert_eq!((r.status, r.detail().as_str()), (422, sentence), "{body}");
    }
    let s = site.eng().settings();
    assert_eq!((s.autostart, s.council.len(), s.maker.kind.as_str(), s.lease_ttl_s), (true, 3, "dryrun", 900.0));
    assert_eq!((s.dryrun_seed, s.sandbox_domains.len()), (2026, 0));
}

#[test]
fn test_a_refused_body_changes_none_of_its_settings() {
    let site = site();
    let r = site.put("/api/settings", json!({"pool_size": 4, "autostart": null}));
    assert_eq!((r.status, r.detail().as_str()), (422, "autostart must be true or false."));
    assert_eq!(site.eng().settings().pool_size, 10);
}

#[test]
fn test_numbers_given_as_text_that_python_reads_stay_allowed() {
    let site = site();
    let body = json!({"lease_ttl_s": "1200", "heartbeat_s": " 5 ", "dryrun_seed": "7", "autostart": false,
                      "sandbox_domains": ["a.example"]});
    let r = site.put("/api/settings", body);
    assert_eq!(r.status, 200, "{}", r.text());
    let s = site.eng().settings();
    assert_eq!((s.lease_ttl_s, s.heartbeat_s, s.dryrun_seed, s.autostart), (1200.0, 5.0, 7, false));
    assert_eq!(s.sandbox_domains, vec!["a.example".to_string()]);
}

#[test]
fn test_a_body_that_is_not_json_is_415() {
    let site = site();
    let form = [("content-type", "application/x-www-form-urlencoded")];
    let r = site.send("PUT", "/api/settings", &form, Some(json!({"pool_size": 3})));
    assert_eq!((r.status, r.detail().as_str()), (415, "Send JSON (Content-Type: application/json)."));
    assert_eq!(site.eng().settings().pool_size, 10);
    // a request without a body needs no type
    assert_eq!(site.send("PUT", "/api/settings", &[("content-type", "text/plain")], None).status, 422);
    let json_type = [("content-type", "application/json; charset=utf-8")];
    assert_eq!(site.send("PUT", "/api/settings", &json_type, Some(json!({"pool_size": 3}))).status, 200);
}

#[test]
fn test_a_put_changes_the_memory_limit_and_the_loops() {
    let site = quiet_site(None, Machine::here(), &[]);
    site.app.pool.start();
    assert_eq!(site.app.pool.status().len(), 10);
    let r = site.put("/api/settings", json!({"pool_size": 3, "memory_limit_gb": 4}));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(site.app.pool.status().len(), 3, "the loops follow the new number");
    assert_eq!(site.app.factory.guard.limits().total, 4 * factory_guard::GB);
    site.app.pool.stop(Duration::from_secs(5));
}

#[test]
fn test_stopping_the_factory_stops_the_supervisor() {
    let site = quiet_site(None, Machine::here(), &[]);
    site.app.supervisor.start();
    assert!(site.app.supervisor.running());
    site.app.stop();
    assert!(!site.app.supervisor.running());
}

#[test]
fn test_every_setting_says_how_it_is_read() {
    let all = factory_core::contracts::Settings::default().to_value();
    for key in all.as_object().unwrap().keys() {
        assert!(super::KINDS.iter().any(|(name, _)| name == key), "{key} is missing in KINDS: a bad value would become its default");
    }
}
