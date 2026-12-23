//! Plain sentences for an agent service that could not work: a usage limit, a missing login, an outage, no network.
//!
//! A failed call that is "away" is not a failed try. The task loop holds the order and tries again later (DESIGN §5.5 E).
//! Both the Claude Code and the command backend use these checks.

use factory_core::py;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

// Each sentence names the service that is away ({who}) or its app ({app}); the login sentence says how to fix it.
pub const LIMIT_MESSAGE: &str = "{who}'s usage limit is reached.";
pub const LOGIN_MESSAGE: &str = "{app} is not logged in. Run `{program}` once and log in.";
pub const BUSY_MESSAGE: &str = "{who} is overloaded right now.";
pub const NETWORK_MESSAGE: &str = "{who} could not be reached.";

/// The text rules, in order: the first one that matches decides the sentence.
static TEXT_RULES: LazyLock<[(&str, Regex); 4]> = LazyLock::new(|| {
    [
        (LOGIN_MESSAGE, re(r"not logged in|please run /login|invalid api key|authentication")),
        (LIMIT_MESSAGE, re(r"usage limit|limit reached|hit your .{0,40}limit|rate limit|credit balance")),
        (BUSY_MESSAGE, re(r"overloaded")),
        (NETWORK_MESSAGE, re(r"connection error|econnrefused|enotfound|network error")),
    ]
});

/// The patterns are fixed texts that the tests use, so they always compile.
fn re(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){pattern}")).expect("a fixed pattern")
}

/// The sentence for a person when the service could not work, or None when the failure is the call's own.
/// `who` is "Claude" and `program` is "claude" for Claude Code. `status` is the API's HTTP status, when it gave one.
pub fn away_reason(text: &str, status: Option<&Value>, rate_rejected: bool, who: &str, program: &str) -> Option<String> {
    let message = message_for(text, status, rate_rejected)?;
    let app = if who == "Claude" { "Claude Code" } else { who };
    Some(message.replace("{who}", who).replace("{app}", app).replace("{program}", program))
}

fn message_for(text: &str, status: Option<&Value>, rate_rejected: bool) -> Option<&'static str> {
    if let Some((message, _)) = TEXT_RULES.iter().find(|(_, pattern)| pattern.is_match(text)) {
        return Some(message);
    }
    if let Some(message) = status_code(status).and_then(status_message) {
        return Some(message);
    }
    rate_rejected.then_some(LIMIT_MESSAGE)
}

fn status_message(code: i64) -> Option<&'static str> {
    match code {
        401 | 403 => Some(LOGIN_MESSAGE),
        408 => Some(NETWORK_MESSAGE),
        429 => Some(LIMIT_MESSAGE),
        500 | 502 | 503 | 504 | 529 => Some(BUSY_MESSAGE),
        _ => None,
    }
}

/// Python's `int(status)`: a whole number, or a text of one. None for anything else.
fn status_code(status: Option<&Value>) -> Option<i64> {
    match status? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// The start of an error message, on one line, for a person when no plain sentence fits.
pub fn first_sentence(text: &str, n: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = py::head(&line, n);
    if cut.is_empty() { "The agent failed.".to_string() } else { cut.to_string() }
}

#[cfg(test)]
#[path = "away_tests.rs"]
mod tests;
