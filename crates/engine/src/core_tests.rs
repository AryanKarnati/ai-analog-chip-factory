//! Tests of the small helpers in core.rs: the texts of sealed items, the byte forms of a text, forms that differ,
//! how values and lists read in a message, names, files under a folder, and titles.

use super::*;
use indexmap::IndexSet;
use serde_json::json;

#[test]
fn sealed_texts_keeps_long_strings_at_any_depth() {
    let item = json!({"a": "short", "b": ["  twenty-char long text here  ", 5, {"c": "another long enough text"}]});
    let texts = sealed_texts(&item);
    assert_eq!(texts, IndexSet::from(["twenty-char long text here".to_string(), "another long enough text".to_string()]));
}

#[test]
fn byte_forms_are_plain_utf8_and_json_escaped() {
    assert_eq!(byte_forms("a\"b"), IndexSet::from([b"a\"b".to_vec(), br#"a\"b"#.to_vec()]));
    let accented = byte_forms("é");
    assert!(accented.contains("é".as_bytes()));
    assert!(accented.contains(br"\u00e9".as_slice()));
}

#[test]
fn holds_sealed_finds_a_text_in_any_form() {
    let text = "say \"hi\" now".to_string();
    let texts = [text.clone()];
    assert!(holds_sealed(br#"{"x": "say \"hi\" now"}"#, &texts));
    assert!(holds_sealed(b"say \"hi\" now", &texts));
    assert!(!holds_sealed(b"nothing here", &texts));
    assert!(!holds_sealed(b"say", &texts));
    let none: Vec<String> = Vec::new();
    assert!(!holds_sealed(b"say \"hi\" now", &none));
}

#[test]
fn changed_fields_lists_each_flat_field_that_differs() {
    let old = json!({"a": 1, "b": {"c": 2}});
    let new = json!({"a": 1.0, "b": {"c": 3}, "d": "x"});
    let changed = changed_fields(Some(&old), Some(&new));
    assert_eq!(changed, vec![
        ("b.c".to_string(), json!(2), json!(3)),
        ("d".to_string(), Value::Null, json!("x")),
    ]);
    assert!(changed_fields(None, None).is_empty());
}

#[test]
fn show_reads_a_value_as_a_message_does() {
    assert_eq!(show(&Value::Null), "none");
    assert_eq!(show(&json!(true)), "true");
    assert_eq!(show(&json!("abc")), "abc");
    assert_eq!(show(&json!(1.0)), "1.0");
    assert_eq!(show(&json!({"b": 1, "a": 2})), r#"{"a": 2, "b": 1}"#);
    let long = show(&json!("x".repeat(100)));
    assert_eq!(long.chars().count(), 60);
    assert!(long.ends_with('…'));
}

#[test]
fn runs_again_names_one_or_more_tasks() {
    assert_eq!(runs_again(&[]), "");
    assert_eq!(runs_again(&["flow-check".to_string()]), "flow-check runs again.");
    assert_eq!(runs_again(&["a".to_string(), "b".to_string()]), "a and b run again.");
    assert_eq!(runs_again(&["a".to_string(), "b".to_string(), "c".to_string()]), "a, b and c run again.");
}

#[test]
fn joined_reads_a_list_as_english() {
    assert_eq!(joined(&[]), "");
    assert_eq!(joined(&["a".to_string()]), "a");
    assert_eq!(joined(&["a".to_string(), "b".to_string()]), "a and b");
    assert_eq!(joined(&["a".to_string(), "b".to_string(), "c".to_string()]), "a, b and c");
}

#[test]
fn name_error_refuses_reserved_and_bad_names() {
    assert_eq!(name_error("summary"), Some("the factory keeps for itself"));
    assert_eq!(name_error("ok_name-1.2"), None);
    assert_eq!(name_error("a".repeat(64).as_str()), None);
    assert_eq!(name_error("a".repeat(65).as_str()), Some("that is not allowed"));
    assert_eq!(name_error("bad/name"), Some("that is not allowed"));
    assert_eq!(name_error(""), Some("that is not allowed"));
    assert_eq!(name_error("x\n"), Some("that is not allowed"));
}

#[test]
#[cfg(unix)]
fn inside_finds_only_files_under_the_folder() {
    let root = tempfile::tempdir().unwrap();
    let inner = root.path().join("inner");
    std::fs::create_dir_all(inner.join("a")).unwrap();
    std::fs::write(inner.join("a").join("b.txt"), "in").unwrap();
    std::fs::write(root.path().join("secret.txt"), "out").unwrap();
    std::os::unix::fs::symlink(root.path().join("secret.txt"), inner.join("link.txt")).unwrap();
    let base = inner.canonicalize().unwrap();

    assert_eq!(inside(None, "a/b.txt"), None);
    assert_eq!(inside(Some(&inner), ""), None);
    assert_eq!(inside(Some(&inner), "a/b.txt"), Some(base.join("a").join("b.txt")));
    assert_eq!(inside(Some(&inner), "../secret.txt"), None);
    assert_eq!(inside(Some(&inner), "link.txt"), None);
    assert_eq!(inside(Some(&inner), "missing.txt"), None);
    assert_eq!(inside(Some(&inner), "a"), None); // a folder is not a file
}

#[test]
fn title_key_keeps_only_letters_and_digits_in_lower_case() {
    assert_eq!(title_key("Hello, World! 2"), "helloworld2");
    assert_eq!(title_key("  Ünï-code "), "ünïcode");
    assert_eq!(title_key("Q-24"), title_key("q 24"));
}

#[test]
fn contains_finds_a_part_anywhere_in_the_data() {
    assert!(contains(b"hello world", b"world"));
    assert!(contains(b"hello", b""));
    assert!(contains(b"aaab", b"aab"));
    assert!(contains(b"xxhellhello", b"hello"));
    assert!(!contains(b"abc", b"abcd"));
    assert!(!contains(b"", b"a"));
    assert!(!contains(b"bb", b"ba"));
}

#[test]
fn title_key_keeps_letters_and_digits_but_not_combining_marks() {
    assert_eq!(title_key("की"), "क");
}

#[test]
fn same_counts_true_as_one_and_false_as_zero() {
    assert!(same(&json!(true), &json!(1)));
    assert!(same(&json!(false), &json!(0.0)));
    assert!(same(&json!([true]), &json!([1])));
    assert!(!same(&json!(true), &json!(2)));
    assert!(!same(&json!(true), &json!("1")));
    assert!(!same(&json!(false), &Value::Null));
}

#[test]
#[cfg(unix)]
fn inside_follows_python_for_missing_parts_and_trailing_slashes() {
    let root = tempfile::tempdir().unwrap();
    let inner = root.path().join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("a.txt"), "in").unwrap();
    std::fs::write(root.path().join("secret.txt"), "out").unwrap();
    let base = inner.canonicalize().unwrap();

    assert_eq!(inside(Some(&inner), "nope/../a.txt"), Some(base.join("a.txt")));
    assert_eq!(inside(Some(&inner), "a.txt/"), Some(base.join("a.txt")));
    assert_eq!(inside(Some(&inner), "nope/../../secret.txt"), None);
}
