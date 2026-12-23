//! Who may ask: only this computer's names, and only the dashboard's own pages may change something. And the headers that keep
//! what agents made from ever running as a page.

use super::{App, Refusal};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

pub const ALLOWED_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "[::1]", "testserver"];
const HOST_REFUSED: &str = "This factory only answers on this computer.";
const ORIGIN_REFUSED: &str = "The request came from another site, so it was refused.";
/// What agents made is data. A browser must never run it as a page with the dashboard's rights, so the files route sends these
/// on every answer, and a file a browser would run is sent as a download instead.
const AGENT_FILE_HEADERS: [(&str, &str); 2] = [
    ("x-content-type-options", "nosniff"),
    ("content-security-policy", "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:"),
];
const FRAME_POLICY: &str = "frame-ancestors 'self'";

/// None when the request may go on, else the sentence that refuses it. `hosts`: names allowed besides ALLOWED_HOSTS.
pub fn same_origin_problem(method: &Method, headers: &HeaderMap, hosts: &[String]) -> Option<&'static str> {
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = if host.starts_with('[') {
        host.find(']').map_or("", |end| &host[..=end])
    } else {
        host.split(':').next().unwrap_or("")
    };
    let allowed = ALLOWED_HOSTS.iter().copied().chain(hosts.iter().map(String::as_str));
    if !allowed.into_iter().any(|a| a.eq_ignore_ascii_case(name)) {
        return Some(HOST_REFUSED);
    }
    if ![Method::POST, Method::PUT, Method::PATCH, Method::DELETE].contains(method) {
        return None;
    }
    if let Some(origin) = headers.get("origin") {
        let origin = origin.to_str().unwrap_or("");
        if !netloc(origin).eq_ignore_ascii_case(host) {
            return Some(ORIGIN_REFUSED);
        }
    }
    if let Some(site) = headers.get("sec-fetch-site") {
        if !matches!(site.to_str(), Ok("same-origin" | "none")) {
            return Some(ORIGIN_REFUSED);
        }
    }
    None
}

/// The host part of a web address: "localhost:8765" of "http://localhost:8765/x". Empty when there is no "//".
fn netloc(url: &str) -> &str {
    let Some((_, rest)) = url.split_once("//") else { return "" };
    rest.split(['/', '?', '#']).next().unwrap_or("")
}

/// The files route: /api/orders/{oid}/files/…
fn is_agent_file_route(path: &str) -> bool {
    path.strip_prefix("/api/orders/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(oid, tail)| !oid.is_empty() && tail.starts_with("files/"))
}

/// Around every request.
pub async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if let Some(problem) = same_origin_problem(request.method(), request.headers(), &app.hosts) {
        return Refusal::new(403, problem).into_response();
    }
    let agent_file = is_agent_file_route(request.uri().path());
    let mut response = next.run(request).await;
    if agent_file {
        for (name, value) in AGENT_FILE_HEADERS {
            response.headers_mut().insert(HeaderName::from_static(name), HeaderValue::from_static(value));
        }
    }
    let policy = HeaderName::from_static("content-security-policy");
    if !response.headers().contains_key(&policy) {
        response.headers_mut().insert(policy, HeaderValue::from_static(FRAME_POLICY));
    }
    response
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
