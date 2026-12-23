//! Text exactly as Python writes it.
//!
//! The database compares stored JSON as text, and the messages were written with Python's number formats. Orders made by
//! the Python factory must keep their meaning here, so JSON, floats and `repr` follow Python to the letter.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// `json.loads(text)`. Python also reads what is not JSON: NaN and the infinities (written so by Python programs), numbers
/// that are too large, and half of a surrogate pair. The first three become null, since nothing can be counted with them,
/// and the last becomes the replacement character.
pub fn loads(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|e| match as_plain_json(text) {
        Some(plain) => serde_json::from_str(&plain),
        None => Err(e),
    })
}

/// The text with everything that only Python reads replaced, or None when there is nothing to replace.
fn as_plain_json(text: &str) -> Option<String> {
    const NOT_NUMBERS: [&str; 3] = ["NaN", "Infinity", "-Infinity"];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut in_text = false;
    while let Some(c) = rest.chars().next() {
        let mut take = c.len_utf8();
        let mut put = None;
        if in_text && c == '\\' {
            (take, put) = escape_of(rest);
        } else if c == '"' {
            in_text = !in_text;
        } else if !in_text && let Some(word) = NOT_NUMBERS.iter().find(|w| rest.starts_with(**w)) {
            (take, put) = (word.len(), Some("null"));
        } else if !in_text && (c == '-' || c.is_ascii_digit()) {
            take = rest.find(|c: char| !matches!(c, '0'..='9' | '+' | '-' | '.' | 'e' | 'E')).unwrap_or(rest.len());
            put = rest[..take].parse::<f64>().is_ok_and(f64::is_infinite).then_some("null");
        }
        out.push_str(put.unwrap_or(&rest[..take]));
        rest = &rest[take..];
    }
    (out != text).then_some(out)
}

/// How long the escape at the start of the text is, and what replaces it when it is half of a surrogate pair.
fn escape_of(text: &str) -> (usize, Option<&'static str>) {
    let unit = |at: usize| {
        let hex = text.get(at..at + 6)?.strip_prefix("\\u")?;
        u32::from_str_radix(hex, 16).ok()
    };
    match (unit(0), unit(6)) {
        (Some(0xD800..=0xDBFF), Some(0xDC00..=0xDFFF)) => (12, None),
        (Some(0xD800..=0xDFFF), _) => (6, Some("\\ufffd")),
        _ => (1 + text[1..].chars().next().map_or(0, char::len_utf8), None),
    }
}

/// How `dumps_with` writes JSON. The default is `json.dumps(value)`.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub sort_keys: bool,
    /// `ensure_ascii`: everything outside plain ASCII becomes \uXXXX.
    pub ascii: bool,
    pub indent: Option<usize>,
}

impl Default for Style {
    fn default() -> Self {
        Style { sort_keys: false, ascii: true, indent: None }
    }
}

/// `json.dumps(value)`.
pub fn dumps(value: &Value) -> String {
    dumps_with(value, Style::default())
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps_text(value: &Value) -> String {
    dumps_with(value, Style { ascii: false, ..Style::default() })
}

/// `json.dumps(value, sort_keys=True, ensure_ascii=False)`: how the database stores every value.
pub fn dumps_store(value: &Value) -> String {
    dumps_with(value, Style { sort_keys: true, ascii: false, indent: None })
}

/// `json.dumps(value, indent=2)`; add `sort_keys` or `ensure_ascii=False` through the arguments.
pub fn dumps_pretty(value: &Value, sort_keys: bool, ascii: bool) -> String {
    dumps_with(value, Style { sort_keys, ascii, indent: Some(2) })
}

pub fn dumps_with(value: &Value, style: Style) -> String {
    let mut out = String::new();
    write_json(&mut out, value, style, 0);
    out
}

fn new_line(out: &mut String, style: Style, level: usize) {
    if let Some(n) = style.indent {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', n * level));
    }
}

fn write_json(out: &mut String, value: &Value, style: Style, level: usize) {
    let between = if style.indent.is_some() { "," } else { ", " };
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number(n)),
        Value::String(s) => json_string(out, s, style.ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(between);
                }
                new_line(out, style, level + 1);
                write_json(out, item, style, level + 1);
            }
            new_line(out, style, level);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, v)) in ordered(map, style.sort_keys).into_iter().enumerate() {
                if i > 0 {
                    out.push_str(between);
                }
                new_line(out, style, level + 1);
                json_string(out, k, style.ascii);
                out.push_str(": ");
                write_json(out, v, style, level + 1);
            }
            new_line(out, style, level);
            out.push('}');
        }
    }
}

fn ordered(map: &Map<String, Value>, sort: bool) -> Vec<(&String, &Value)> {
    let mut items: Vec<_> = map.iter().collect();
    if sort {
        items.sort_by(|a, b| a.0.cmp(b.0));
    }
    items
}

fn json_string(out: &mut String, text: &str, ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && !(' '..='~').contains(&c)) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A JSON number as Python prints it: whole numbers as they are, floats as `repr`.
pub fn number(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if n.is_f64() => float_repr(f),
        _ => n.to_string(),
    }
}

/// Splits a finite float into its sign, its shortest digits and the power of ten of its first digit.
fn digits_of(f: f64) -> (bool, String, i32) {
    let mut text = format!("{:e}", f.abs());
    // Two shortest texts can be equally near. Python takes the one that ends in an even digit, Rust the upper one.
    let places = text.find('e').unwrap_or(1).saturating_sub(2);
    let even = format!("{:.*e}", places, f.abs());
    if even != text && even.parse() == Ok(f.abs()) {
        text = even;
    }
    let (mantissa, exp) = text.split_once('e').expect("Rust always writes an exponent here");
    (f.is_sign_negative(), mantissa.replace('.', ""), exp.parse().expect("the exponent is a whole number"))
}

/// `repr(float)`: the shortest text that reads back as the same number, `1.0`, `0.0001`, `1e-05`, `1e+16`, `nan`, `inf`.
pub fn float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let (negative, digits, exp) = digits_of(f);
    let body = if (-4..16).contains(&exp) { plain_digits(&digits, exp, true) } else { with_exponent(&digits, exp) };
    format!("{}{body}", if negative { "-" } else { "" })
}

fn plain_digits(digits: &str, exp: i32, keep_point: bool) -> String {
    let point = exp + 1;
    if point <= 0 {
        return format!("0.{}{digits}", "0".repeat(-point as usize));
    }
    let point = point as usize;
    if digits.len() <= point {
        let whole = format!("{digits}{}", "0".repeat(point - digits.len()));
        return if keep_point { format!("{whole}.0") } else { whole };
    }
    format!("{}.{}", &digits[..point], &digits[point..])
}

fn with_exponent(digits: &str, exp: i32) -> String {
    let rest = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
    format!("{}{rest}e{}{:02}", &digits[..1], if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// `f"{x:g}"`: six significant digits, no trailing zeros, an exponent below 1e-4 and from 1e6.
pub fn fmt_g(x: f64) -> String {
    if !x.is_finite() {
        return float_repr(x);
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let text = format!("{:.5e}", x.abs());
    let (mantissa, exp) = text.split_once('e').expect("Rust always writes an exponent here");
    let exp: i32 = exp.parse().expect("the exponent is a whole number");
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let body = if (-4..6).contains(&exp) { plain_digits(digits, exp, false) } else { with_exponent(digits, exp) };
    format!("{}{body}", if x < 0.0 { "-" } else { "" })
}

/// Python's `sum(...)` of floats (3.12 and later): what each addition loses is kept and added at the end (Neumaier). Ten times
/// 0.1 is 1.0 here, not 0.9999999999999999, and limits are compared with such sums.
pub fn sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut lost) = (0.0f64, 0.0f64);
    for x in values {
        let next = total + x;
        lost += if total.abs() >= x.abs() { (total - next) + x } else { (x - next) + total };
        total = next;
    }
    if lost != 0.0 && lost.is_finite() { total + lost } else { total }
}

/// `round(x, n)`.
pub fn round_to(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// `str(value)`: what an f-string shows for a value read from JSON. Text stays as it is, null is None.
pub fn str_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// `repr(value)` of a value read from JSON.
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::Number(n) => number(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter().map(|(k, v)| format!("{}: {}", repr_str(k), repr(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// `repr(text)`: single quotes, unless the text holds one and no double quote.
pub fn repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if printable(c) => out.push(c),
            c => out.push_str(&match c as u32 {
                n @ ..0x100 => format!("\\x{n:02x}"),
                n @ ..0x10000 => format!("\\u{n:04x}"),
                n => format!("\\U{n:08x}"),
            }),
        }
    }
    out.push(quote);
    out
}

/// `ch.isprintable()`: no control, format, private or unassigned character, and no white space but the plain space.
fn printable(ch: char) -> bool {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}]").expect("a valid pattern"));
    if ch.is_ascii() { !ch.is_ascii_control() } else { !HIDDEN.is_match(ch.encode_utf8(&mut [0; 4])) }
}

/// What `str.split()` and `str.strip()` take for white space.
fn space(ch: char) -> bool {
    ch.is_whitespace() || ('\x1c'..='\x1f').contains(&ch)
}

/// `text.strip()`
pub fn strip(text: &str) -> &str {
    text.trim_matches(space)
}

/// `text.rstrip()`
pub fn strip_end(text: &str) -> &str {
    text.trim_end_matches(space)
}

/// `" ".join(text.split())[:limit]`: the text on one line, cut to `limit` characters.
pub fn one_line(text: &str, limit: usize) -> String {
    let line = text.split(space).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    head(&line, limit).to_string()
}

/// Python's truth: what `if value:` decides for a value read from JSON.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// Text as Python reads it in text mode (universal newlines): `\r\n` and a lone `\r` both become `\n`. Bytes that are not
/// UTF-8 become the replacement character, as Python's `errors="replace"` does.
pub fn universal_newlines(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n").replace('\r', "\n")
}

/// The pieces of one line of bytes, split the way Python's text-mode lines are: a line ends at `\n`, `\r\n` or `\r`. The
/// piece is what `split(b'\n')` gave (without its newline); a trailing `\r` of it is part of the newline.
pub fn line_pieces(piece: &[u8]) -> impl Iterator<Item = &[u8]> {
    piece.strip_suffix(b"\r").unwrap_or(piece).split(|&b| b == b'\r')
}

/// `text[:n]`: at most n characters (never a part of one).
pub fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// `text[-n:]`: the last n characters.
pub fn tail(text: &str, n: usize) -> &str {
    let count = text.chars().count();
    if count <= n { text } else { &text[text.char_indices().nth(count - n).map_or(0, |(i, _)| i)..] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Every expected text below was printed by Python 3.12.

    /// Against Python's own sum on 3,000 lists of very unlike numbers.
    #[test]
    fn sums_are_pythons() {
        let mut dice = crate::pyrandom::Random::from_text("sums");
        let lists: Vec<Vec<f64>> = (0..3000)
            .map(|_| (0..dice.below(12)).map(|_| dice.uniform(-1.0, 1.0) * 10f64.powi(dice.below(24) as i32 - 6)).collect())
            .chain([vec![0.1; 10], vec![1e308, 1e308, -1e308], vec![1.0, 1e100, 1.0, -1e100], vec![]])
            .collect();
        let code = "import json,sys; print(json.dumps([repr(float(sum(x))) for x in json.load(sys.stdin)]))";
        let mut child = std::process::Command::new("python3").args(["-I", "-c", code])
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), serde_json::to_string(&lists).unwrap().as_bytes()).unwrap();
        let said: Vec<String> = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        for (list, want) in lists.iter().zip(&said) {
            assert_eq!(&float_repr(sum(list.iter().copied())), want, "{list:?}");
        }
        assert_eq!(said.len(), lists.len());
    }

    #[test]
    fn floats_read_as_python_writes_them() {
        for (f, want) in [
            (1.0, "1.0"), (0.1, "0.1"), (1e-4, "0.0001"), (1e-5, "1e-05"), (-2.40222e-5, "-2.40222e-05"),
            (1e15, "1000000000000000.0"), (1e16, "1e+16"), (1.5e300, "1.5e+300"), (123456789.125, "123456789.125"),
            (-0.0, "-0.0"), (5e-324, "5e-324"), (0.30000000000000004, "0.30000000000000004"), (100.0, "100.0"),
        ] {
            assert_eq!(float_repr(f), want);
        }
    }

    #[test]
    #[allow(clippy::excessive_precision)]       // the digits beyond a float's precision are the point
    fn of_two_shortest_texts_the_even_one_is_taken() {
        for (f, want) in [(111659285584252.125, "111659285584252.12"), (1184456753338030.25, "1184456753338030.2"),
                          (9007199254740993.0, "9007199254740992.0"), (2f64.powi(70), "1.1805916207174113e+21")] {
            assert_eq!(float_repr(f), want);
        }
    }

    #[test]
    fn what_only_python_reads_is_read() {
        let cases = [
            (r#"{"a": NaN, "b": [Infinity, -Infinity, 1], "NaN": "a NaN \" NaN"}"#,
             json!({"a": null, "b": [null, null, 1], "NaN": "a NaN \" NaN"})),
            (r#"[1e999, -1e999, 1.5, "1e999"]"#, json!([null, null, 1.5, "1e999"])),
            (r#"["\ud83d", "\ud83d\ude00", "\ude00x", "\\ud83d"]"#, json!(["\u{fffd}", "😀", "\u{fffd}x", "\\ud83d"])),
            (r#"{"plain": [1, 2.0, "é"]}"#, json!({"plain": [1, 2.0, "é"]})),
        ];
        for (text, want) in cases {
            assert_eq!(loads(text).unwrap(), want, "{text}");
        }
        for bad in ["", "NaNs", "{\"a\": }", "[1,]", "\"\\", "\"\\u12", "nan"] {
            assert!(loads(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn json_reads_as_python_writes_it() {
        let v = json!({"b": [1, 2.0, null, true], "a": {"ü": "x\n\"é\u{7f}😀"}, "e": [], "f": {}});
        assert_eq!(dumps(&v), "{\"b\": [1, 2.0, null, true], \"a\": {\"\\u00fc\": \"x\\n\\\"\\u00e9\\u007f\\ud83d\\ude00\"}, \"e\": [], \"f\": {}}");
        assert_eq!(dumps_store(&v), "{\"a\": {\"ü\": \"x\\n\\\"é\u{7f}😀\"}, \"b\": [1, 2.0, null, true], \"e\": [], \"f\": {}}");
        assert_eq!(dumps_pretty(&json!({"a": [1, {"b": 2}], "c": []}), false, true),
                   "{\n  \"a\": [\n    1,\n    {\n      \"b\": 2\n    }\n  ],\n  \"c\": []\n}");
    }

    #[test]
    fn g_format() {
        for (f, want) in [(0.0, "0"), (3600.0, "3600"), (1e6, "1e+06"), (123456.0, "123456"), (1234567.0, "1.23457e+06"),
                          (0.0001, "0.0001"), (0.00001234, "1.234e-05"), (2.5, "2.5"), (-7.0, "-7"), (0.1 + 0.2, "0.3"),
                          (999999.5, "1e+06")] {
            assert_eq!(fmt_g(f), want);
        }
    }

    #[test]
    fn white_space() {
        assert_eq!(strip("\x1c \u{2028}a b\x1f\n"), "a b");
        assert_eq!(one_line(" a\x1cb\n\n\u{a0}é  c ", 5), "a b é");
        assert_eq!(one_line(" \n ", 5), "");
    }

    #[test]
    fn repr_and_str() {
        assert_eq!(repr(&json!(["it's", "say \"it's\"", "a\\b", null, true, 1.0])),
                   "[\"it's\", 'say \"it\\'s\"', 'a\\\\b', None, True, 1.0]");
        assert_eq!(repr(&json!({"a": "b"})), "{'a': 'b'}");
        assert_eq!(repr_str("é😀\u{a0}\u{ad}\u{200d}\u{2028}\u{3000}\u{feff}\u{e000}\u{e0001}\u{85}\u{1}\u{7f}"),
                   "'é😀\\xa0\\xad\\u200d\\u2028\\u3000\\ufeff\\ue000\\U000e0001\\x85\\x01\\x7f'");
        assert_eq!(str_of(&json!("plain")), "plain");
        assert_eq!(round_to(2.67549, 4), 2.6755);
        assert_eq!(head("héllo", 2), "hé");
        assert_eq!(tail("héllo", 4), "éllo");
        assert_eq!(tail("ab", 4), "ab");
    }
}
