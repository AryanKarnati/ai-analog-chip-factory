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
        // whole words: Python's "FileNotFoundError" has the letters of ENOTFOUND in it
        (NETWORK_MESSAGE, re(r"connection error|\becon(?:nrefused|nreset)\b|\benotfound\b|network error")),
    ]
});

/// The patterns are fixed texts that the tests use, so they always compile.
fn re(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){pattern}")).expect("a fixed pattern")
}

/// The sentence for a person when the service could not work, or None when the failure is the call's own.
/// `who` is "Claude" and `program` is "claude" for Claude Code. `status` is the API's HTTP status, when it gave one.
pub fn away_reason(text: &str, status: Option<&Value>, rate_rejected: bool, who: &str, program: &str) -> Option<String> {
    let mut scan = TextScan::default();
    scan.feed(text);
    away_sentence(scan.message(), status, rate_rejected, who, program)
}

/// The sentence for a person from the text rule that matched (`message`, see `TextScan`), else the status, else the
/// rate-limit note. Same rules and order as `away_reason`.
pub fn away_sentence(message: Option<&'static str>, status: Option<&Value>, rate_rejected: bool, who: &str,
                     program: &str) -> Option<String> {
    let message = message.or_else(|| status_code(status).and_then(status_message)).or(rate_rejected.then_some(LIMIT_MESSAGE))?;
    let app = if who == "Claude" { "Claude Code" } else { who };
    Some(message.replace("{who}", who).replace("{app}", app).replace("{program}", program))
}

/// Bytes kept from one piece of text to the next, so a rule that spans two pieces is still found.
const CARRY: usize = 512;

/// The text rules, fed piece by piece (a stream that is read as it comes). A rule that matched anywhere counts, and
/// `message` gives the first rule in the list that matched, as one whole text would.
#[derive(Debug, Clone, Default)]
pub struct TextScan {
    carry: String,
    hit: [bool; 4],
}

impl TextScan {
    pub fn feed(&mut self, piece: &str) {
        let window = format!("{}{piece}", self.carry);
        for (hit, (_, pattern)) in self.hit.iter_mut().zip(TEXT_RULES.iter()) {
            *hit |= pattern.is_match(&window);
        }
        let mut cut = window.len().saturating_sub(CARRY);
        while !window.is_char_boundary(cut) {
            cut += 1;
        }
        self.carry = window[cut..].to_string();
    }

    pub fn message(&self) -> Option<&'static str> {
        TEXT_RULES.iter().zip(self.hit).find(|(_, hit)| *hit).map(|((message, _), _)| *message)
    }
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
    let line = py::one_line(text, n);
    if line.is_empty() { "The agent failed.".to_string() } else { line }
}

#[cfg(test)]
#[path = "away_tests.rs"]
mod tests;
