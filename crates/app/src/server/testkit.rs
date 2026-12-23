//! What the server's tests share: a site in a temp folder that answers requests without a network, as Python's TestClient did.
#![allow(dead_code)]

use super::App;
use crate::factory::Factory;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use factory_agents::machine::Machine;
use factory_core::contracts::Settings;
use factory_core::presets::order_form;
use factory_core::store::Store;
use factory_engine::Engine;
use factory_guard::Guard;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

pub struct Site {
    pub app: Arc<App>,
    pub runs: PathBuf,
    runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

/// One answer of the server.
pub struct Said {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}
impl Said {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("no JSON ({e}): {}", self.text()))
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    /// The sentence of a refusal.
    pub fn detail(&self) -> String {
        self.json()["detail"].as_str().unwrap_or_default().to_string()
    }
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }
}

/// A server that was started, without its loops, on this computer.
pub fn site() -> Site {
    site_with(None, Machine::here(), &[])
}
pub fn site_with(settings: Option<Settings>, machine: Arc<Machine>, hosts: &[&str]) -> Site {
    let site = quiet_site(settings, machine, hosts);
    site.app.start(false).unwrap();
    site
}
/// The same before `App::start`.
pub fn quiet_site(settings: Option<Settings>, machine: Arc<Machine>, hosts: &[&str]) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    let factory = Factory::open(&runs, settings, machine, Guard::off()).unwrap();
    let hosts: Vec<String> = hosts.iter().map(|h| h.to_string()).collect();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    Site { app: App::new(factory, &hosts), runs, runtime, _dir: dir }
}

impl Site {
    pub fn eng(&self) -> &Engine {
        &self.app.factory.engine
    }
    pub fn store(&self) -> &Store {
        &self.app.factory.store
    }
    /// A pilot order named "Test order", placed without the web.
    pub fn order(&self) -> String {
        self.eng().place_order(&order_form(&json!({"preset": "pilot", "name": "Test order"})).unwrap()).unwrap()
    }
    pub fn get(&self, path: &str) -> Said {
        self.send("GET", path, &[], None)
    }
    pub fn post(&self, path: &str, body: Value) -> Said {
        self.send("POST", path, &[], Some(body))
    }
    /// A POST with nothing in it.
    pub fn poke(&self, path: &str) -> Said {
        self.send("POST", path, &[], None)
    }
    pub fn put(&self, path: &str, body: Value) -> Said {
        self.send("PUT", path, &[], Some(body))
    }
    /// The Host header is "testserver" unless `headers` holds another.
    pub fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> Said {
        let mut request = Request::builder().method(method).uri(path);
        if !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("host")) {
            request = request.header("host", "testserver");
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let body = match body {
            Some(value) => {
                request = request.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        self.call(request.body(body).unwrap())
    }
    /// A JSON request whose body is the text given, as it is (so that it may hold what a JSON value cannot, such as NaN).
    pub fn send_text(&self, method: &str, path: &str, text: &str) -> Said {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "testserver")
            .header("content-type", "application/json")
            .body(Body::from(text.to_string()))
            .unwrap();
        self.call(request)
    }
    fn call(&self, request: Request<Body>) -> Said {
        self.runtime.block_on(async {
            let answer = self.app.router().oneshot(request).await.unwrap();
            let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
            Said { status, headers, body: answer.into_body().collect().await.unwrap().to_bytes().to_vec() }
        })
    }
}
