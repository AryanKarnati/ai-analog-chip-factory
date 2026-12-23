//! Tests for the plain sentences of an away service (see away.rs).

use super::*;
use serde_json::json;

#[test]
fn test_away_login_names_the_app_and_the_program() {
    let claude = away_reason("Not logged in · Please run /login", None, false, "Claude", "claude");
    assert_eq!(claude.as_deref(), Some("Claude Code is not logged in. Run `claude` once and log in."));
    let other = away_reason("invalid api key", None, false, "Codex", "codex");
    assert_eq!(other.as_deref(), Some("Codex is not logged in. Run `codex` once and log in."));
}

#[test]
fn test_away_text_rules_win_over_the_status() {
    let text = "you hit your weekly limit";
    let limit = Some("Claude's usage limit is reached.");
    assert_eq!(away_reason(text, Some(&json!(500)), false, "Claude", "claude").as_deref(), limit);
}

#[test]
fn test_away_rule_order_decides_when_two_rules_match() {
    // "overloaded" and "rate limit" both match: the limit rule comes first in the list.
    let text = "overloaded, rate limit";
    assert_eq!(away_reason(text, None, false, "Claude", "claude").as_deref(), Some("Claude's usage limit is reached."));
}

#[test]
fn test_away_status_codes_as_numbers_and_as_text() {
    let claude = |status: Value| away_reason("", Some(&status), false, "Claude", "claude");
    assert_eq!(claude(json!(429)).as_deref(), Some("Claude's usage limit is reached."));
    assert_eq!(claude(json!("503")).as_deref(), Some("Claude is overloaded right now."));
    assert_eq!(claude(json!(408)).as_deref(), Some("Claude could not be reached."));
    assert_eq!(claude(json!(400)), None);
    assert_eq!(away_reason("", None, false, "Claude", "claude"), None);
}

#[test]
fn test_away_rate_rejected_alone_is_the_limit() {
    assert_eq!(away_reason("", None, true, "Claude", "claude").as_deref(), Some("Claude's usage limit is reached."));
}

#[test]
fn test_away_hit_your_limit_needs_the_word_within_40_characters_on_one_line() {
    let near = format!("hit your {}limit", "x".repeat(10));
    assert!(away_reason(&near, None, false, "Claude", "claude").is_some());
    let far = format!("hit your {}limit", "x".repeat(50));
    assert_eq!(away_reason(&far, None, false, "Claude", "claude"), None);
    let split = "hit your\nlimit";
    assert_eq!(away_reason(split, None, false, "Claude", "claude"), None);
}

#[test]
fn test_away_ordinary_failure_is_not_away() {
    assert_eq!(away_reason("bad request", Some(&json!(400)), false, "Claude", "claude"), None);
}

/// An agent's own Python error must not hold the whole order as if there were no network.
#[test]
fn a_missing_file_is_not_a_missing_network() {
    let own = "FileNotFoundError: [Errno 2] No such file or directory: 'outputs/a.json'";
    assert_eq!(away_reason(own, None, false, "Claude", "claude"), None);
    for text in ["getaddrinfo ENOTFOUND api.anthropic.com", "connect ECONNREFUSED 127.0.0.1:443", "read ECONNRESET", "Connection error."] {
        let reason = away_reason(text, None, false, "Claude", "claude");
        assert_eq!(reason.as_deref(), Some("Claude could not be reached."), "{text}");
    }
}

#[test]
fn test_first_sentence_joins_lines_and_cuts_at_n() {
    assert_eq!(first_sentence("a\n  b\tc", 160), "a b c");
    assert_eq!(first_sentence("abcdef", 3), "abc");
    assert_eq!(first_sentence("  \n ", 160), "The agent failed.");
}
