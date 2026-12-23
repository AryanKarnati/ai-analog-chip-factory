//! Order presets, the order form (DESIGN.md §8.2.1) and the two settings presets (dryrun, live).
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use crate::Result;
use crate::contracts::Settings;
use serde_json::{Value, json};

/// The blueprint's factory: 10 maker loops, and several unlike approaches at once. "Several" is read as 3, the least.
pub const BLUEPRINT_LOOPS: i64 = 10;
pub const BLUEPRINT_APPROACHES: i64 = 3;

/// The blueprint's own example order (preset "order1").
pub fn order1() -> Value {
    json!({
        "name": "Order 1 — Llama 3.1 8B",
        "preset": "order1",
        "model": "meta-llama/Llama-3.1-8B",
        "decoding": "greedy",
        "targets": {
            "tokens_per_s": 20000,
            "context_len": 131072,
            "users_per_chip": 1,
            "tokens_per_j": null,
            "accuracy_floor": 0.99
        },
        "budget_usd": null,
        "process_candidates": [],
        "adapters_allowed": false,
        "give_up_first": [
            "users per chip",
            "tokens/J",
            "context length",
            "tokens/s"
        ],
        "notes": ""
    })
}
/// The small first order (preset "pilot").
pub fn pilot() -> Value {
    json!({
        "name": "Pilot — tiny model on IHP SG13G2",
        "preset": "pilot",
        "model": "roneneldan/TinyStories-1M",
        "decoding": "greedy",
        "targets": {
            "tokens_per_s": 1000,
            "context_len": 256,
            "users_per_chip": 1,
            "tokens_per_j": null,
            "accuracy_floor": 0.99
        },
        "budget_usd": null,
        "process_candidates": [
            "IHP SG13G2 (open PDK)"
        ],
        "adapters_allowed": false,
        "give_up_first": [
            "tokens/s",
            "context length"
        ],
        "notes": ""
    })
}
/// {"order1": …, "pilot": …}
pub fn presets() -> Value {
    json!({"order1": order1(), "pilot": pilot()})
}
/// The settings of "dryrun" or "live"; None for another name.
pub fn settings_preset(mode: &str) -> Option<Settings> { todo!() }
/// Fills a posted order form from its preset. Error::Invalid in plain words for a field that cannot be used.
pub fn order_form(body: &Value) -> Result<Value> { todo!() }
/// What the Start box of a live order says: the loops, the approaches, and the spend limits, in plain sentences.
pub fn start_lines(settings: &Settings) -> Vec<String> { todo!() }
