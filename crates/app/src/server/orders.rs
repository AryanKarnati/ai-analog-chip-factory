//! Orders: placing, changing, starting and pausing them, their settings, their snapshot, and the bundle for the foundry.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::App;
use axum::Router;
use std::sync::Arc;

/// GET and POST /api/orders; GET /api/orders/{oid}; PUT …/form, …/settings; POST …/retry, …/start, …/resume, …/pause;
/// GET …/covers/{tid}, …/rungs, …/bundle, …/spec, …/snapshot; GET /api/preflight
pub fn routes() -> Router<Arc<App>> { todo!() }
