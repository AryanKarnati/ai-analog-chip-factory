//! The gate: which hosts answer, which sites may change something, and the frame policy.

use crate::server::testkit::{site, site_with};
use factory_agents::machine::Machine;
use serde_json::json;

const CROSS_SITE: &str = "The request came from another site, so it was refused.";

#[test]
fn test_cross_site_start_is_refused_and_changes_nothing() {
    let site = site();
    let oid = site.order();
    assert_eq!(site.poke(&format!("/api/orders/{oid}/pause")).json()["status"], "paused");
    for header in [("Origin", "http://evil.example"), ("Sec-Fetch-Site", "cross-site"), ("Origin", "null")] {
        let r = site.send("POST", &format!("/api/orders/{oid}/start"), &[header], None);
        assert_eq!(r.status, 403, "{header:?}");
        assert_eq!(r.json(), json!({"detail": CROSS_SITE}));
    }
    assert_eq!(site.get(&format!("/api/orders/{oid}")).json()["status"], "paused");
}

#[test]
fn test_same_origin_start_works() {
    let site = site();
    let oid = site.order();
    site.poke(&format!("/api/orders/{oid}/pause"));
    let headers = [("Origin", "http://testserver"), ("Sec-Fetch-Site", "same-origin")];
    let r = site.send("POST", &format!("/api/orders/{oid}/start"), &headers, None);
    assert_eq!((r.status, r.json()["status"].as_str()), (200, Some("running")));
    let r = site.send("POST", &format!("/api/orders/{oid}/pause"), &[("Sec-Fetch-Site", "none")], None);
    assert_eq!(r.status, 200);
}

#[test]
fn test_requests_without_origin_work() {
    let site = site();
    let oid = site.order();
    assert_eq!(site.poke(&format!("/api/orders/{oid}/pause")).status, 200);
    let r = site.send("GET", &format!("/api/orders/{oid}"), &[("Origin", "http://evil.example")], None);
    assert_eq!(r.status, 200);
}

#[test]
fn test_strange_host_is_refused() {
    let site = site();
    let r = site.send("GET", "/api/health", &[("Host", "evil.example:8765")], None);
    assert_eq!(r.status, 403);
    assert_eq!(r.json(), json!({"detail": "This factory only answers on this computer."}));
    assert_eq!(site.send("GET", "/api/health", &[("Host", "127.0.0.1:8765")], None).status, 200);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "[::1]:8765")], None).status, 200);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "LOCALHOST:8765")], None).status, 200);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "[::1")], None).status, 403);
}

#[test]
fn test_a_strange_host_is_refused_on_every_path() {
    let site = site();
    let r = site.send("GET", "/nowhere", &[("Host", "evil.example")], None);
    assert_eq!(r.status, 403);
}

#[test]
fn test_no_other_site_may_frame_the_dashboard() {
    let site = site();
    for path in ["/", "/api/health"] {
        assert_eq!(site.get(path).header("content-security-policy"), "frame-ancestors 'self'", "{path}");
    }
}

#[test]
fn test_allowed_hosts_are_added_to_this_computers_names() {
    let site = site_with(None, Machine::here(), &["factory.local"]);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "factory.local:8765")], None).status, 200);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "127.0.0.1:8765")], None).status, 200);
    assert_eq!(site.send("GET", "/api/health", &[("Host", "other.local:8765")], None).status, 403);
}

#[test]
fn test_a_write_from_another_site_is_refused_for_every_write_method() {
    let site = site();
    let before = site.get("/api/settings").json()["pool_size"].clone();
    for method in ["PUT", "PATCH", "DELETE"] {
        let r = site.send(method, "/api/settings", &[("Origin", "http://evil.example")], Some(json!({"pool_size": 3})));
        assert_eq!(r.status, 403, "{method}");
        assert_eq!(r.detail(), CROSS_SITE);
    }
    assert_eq!(site.get("/api/settings").json()["pool_size"], before);
}

#[test]
fn test_origin_must_be_exactly_this_host() {
    let site = site();
    let oid = site.order();
    site.poke(&format!("/api/orders/{oid}/pause"));
    for origin in ["http://testserver.evil.example", "http://evil.example/testserver", "testserver"] {
        let r = site.send("POST", &format!("/api/orders/{oid}/start"), &[("Origin", origin)], None);
        assert_eq!(r.status, 403, "{origin}");
    }
    assert_eq!(site.get(&format!("/api/orders/{oid}")).json()["status"], "paused");
}
