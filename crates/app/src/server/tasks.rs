//! One order's tasks, transcripts, pages and files; signatures, the foundry's answer, the council and the loops.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::App;
use axum::Router;
use std::sync::Arc;

/// GET /api/orders/{oid}/tasks, …/tasks/{tid}, …/attempts/{aid}/transcript, …/pages/{page}, …/pages/{page}/history,
/// …/files/{*path}, …/council; POST …/sign/{tid}, …/foundry; GET /api/loops
pub fn routes() -> Router<Arc<App>> { todo!() }
