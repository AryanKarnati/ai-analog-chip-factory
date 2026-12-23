//! Who may ask: only this computer's names, and only the dashboard's own pages may change something. And the headers that keep
//! what agents made from ever running as a page.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::App;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::Response;
use std::sync::Arc;

pub const ALLOWED_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "[::1]", "testserver"];

/// None when the request may go on, else the sentence that refuses it. `hosts`: names allowed besides ALLOWED_HOSTS.
pub fn same_origin_problem(method: &Method, headers: &HeaderMap, hosts: &[String]) -> Option<&'static str> { todo!() }

/// Around every request.
pub async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response { todo!() }
