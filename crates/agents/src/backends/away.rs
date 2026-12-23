//! Plain sentences for an agent service that could not work: a usage limit, a missing login, an outage, no network.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use serde_json::Value;

/// The sentence for a person when the service could not work, or None when the failure is the call's own.
/// `who` is "Claude" and `program` is "claude" for Claude Code.
pub fn away_reason(text: &str, status: Option<&Value>, rate_rejected: bool, who: &str, program: &str) -> Option<String> { todo!() }
/// The start of an error message, on one line, for a person when no plain sentence fits.
pub fn first_sentence(text: &str, n: usize) -> String { todo!() }
