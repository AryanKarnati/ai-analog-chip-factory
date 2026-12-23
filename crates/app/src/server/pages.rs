//! The static pages: the dashboard and the blueprint's website.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::{App, Reply};
use axum::Router;
use axum::response::Response;
use std::path::Path;
use std::sync::Arc;

/// GET /, /live/graph.html, /blueprint/, /web/{*path}, /blueprint-src/{*path}
pub fn routes() -> Router<Arc<App>> { todo!() }

/// A file as an answer: its bytes and its content type. With `save_as`, the browser saves it under that name instead of
/// showing it. Also used for the files of an order and for the bundle.
pub fn file_answer(path: &Path, save_as: Option<&str>) -> Reply<Response> { todo!() }
