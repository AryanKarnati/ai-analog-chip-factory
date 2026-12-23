//! The settings, this computer's health, the memory and the blueprint.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::{App, Reply};
use axum::Router;
use factory_core::contracts::Settings;
use serde_json::{Map, Value};
use std::sync::Arc;

/// GET /api/health, /api/memory, /api/blueprint, /api/settings; PUT /api/settings; POST /api/settings/preset/{mode}
pub fn routes() -> Router<Arc<App>> { todo!() }

/// The settings after a partial body is merged into `current`. Shared by the factory's and an order's settings. 422 with a plain
/// sentence for the first thing that is wrong.
pub fn merged_settings(current: &Settings, body: &Map<String, Value>) -> Reply<Settings> { todo!() }

/// The settings with `p5_ok` and `council_families` added.
pub fn settings_view(settings: &Settings) -> Value { todo!() }
