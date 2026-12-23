//! Order presets, the order form (DESIGN.md §8.2.1) and the two settings presets (dryrun, live).
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::Result;
use crate::contracts::Settings;
use serde_json::Value;

/// The blueprint's factory: 10 maker loops, and several unlike approaches at once. "Several" is read as 3, the least.
pub const BLUEPRINT_LOOPS: i64 = 10;
pub const BLUEPRINT_APPROACHES: i64 = 3;

/// The blueprint's own example order (preset "order1").
pub fn order1() -> Value { todo!() }
/// The small first order (preset "pilot").
pub fn pilot() -> Value { todo!() }
/// {"order1": …, "pilot": …}
pub fn presets() -> Value { todo!() }
/// The settings of "dryrun" or "live"; None for another name.
pub fn settings_preset(mode: &str) -> Option<Settings> { todo!() }
/// Fills a posted order form from its preset. Error::Invalid in plain words for a field that cannot be used.
pub fn order_form(body: &Value) -> Result<Value> { todo!() }
/// What the Start box of a live order says: the loops, the approaches, and the spend limits, in plain sentences.
pub fn start_lines(settings: &Settings) -> Vec<String> { todo!() }
