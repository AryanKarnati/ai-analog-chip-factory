//! Text exactly as Python writes it.
//!
//! The database compares stored JSON as text, and the messages were written with Python's number formats. Orders made by
//! the Python factory must keep their meaning here, so JSON, floats and `repr` follow Python to the letter.

use serde_json::{Map, Value};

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
    let text = format!("{:e}", f.abs());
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
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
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
    fn repr_and_str() {
        assert_eq!(repr(&json!(["it's", "say \"it's\"", "a\\b", null, true, 1.0])),
                   "[\"it's\", 'say \"it\\'s\"', 'a\\\\b', None, True, 1.0]");
        assert_eq!(repr(&json!({"a": "b"})), "{'a': 'b'}");
        assert_eq!(str_of(&json!("plain")), "plain");
        assert_eq!(round_to(2.67549, 4), 2.6755);
        assert_eq!(head("héllo", 2), "hé");
        assert_eq!(tail("héllo", 4), "éllo");
        assert_eq!(tail("ab", 4), "ab");
    }
}
