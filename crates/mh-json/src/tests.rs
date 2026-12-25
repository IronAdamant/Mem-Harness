use super::*;

#[test]
fn repeated_keys_keep_one_entry_with_the_last_value() {
    let mut v = parse(r#"{"name":"a","x":1,"name":"b"}"#).unwrap();
    assert_eq!(v.to_json(), r#"{"name":"b","x":1}"#);
    v.set("name", Value::str("c"));
    assert_eq!(v.get("name").and_then(Value::as_str), Some("c"));
    v.remove("name");
    assert!(v.get("name").is_none());
}

#[test]
fn obj_with_a_repeated_key_keeps_the_last() {
    let mut v = Value::obj(vec![("a", Value::int(1)), ("a", Value::int(2))]);
    assert_eq!(v.to_json(), r#"{"a":2}"#);
    v.set("a", Value::int(3));
    assert_eq!(v.get("a").and_then(Value::as_i64), Some(3));
}

#[test]
fn unicode_escapes_take_four_hex_digits_only() {
    assert!(parse(r#""\u+041""#).is_err());
    assert!(parse(r#""\u-041""#).is_err());
    assert_eq!(parse(r#""\u0041""#).unwrap(), Value::str("A"));
}

#[test]
fn round_trips_and_keeps_number_text() {
    let src =
        r#"{"id":12345678901234567890,"f":1.50e+3,"s":"a\"b\\c\n","a":[true,false,null],"o":{}}"#;
    let v = parse(src).unwrap();
    assert_eq!(v.to_json(), src);
    assert_eq!(
        v.get("id").unwrap(),
        &Value::Num("12345678901234567890".into())
    );
}

#[test]
fn decodes_surrogate_pairs() {
    assert_eq!(parse(r#""😀""#).unwrap(), Value::str("😀"));
    assert_eq!(parse(r#""\ud83d""#).unwrap(), Value::str("\u{fffd}"));
    assert_eq!(parse(r#""a\udc00b""#).unwrap(), Value::str("a\u{fffd}b"));
    // A high surrogate followed by an escape that is not a low one.
    assert_eq!(parse(r#""\ud83dA""#).unwrap(), Value::str("\u{fffd}A"));
    assert_eq!(parse(r#""\ud83d😀""#).unwrap(), Value::str("\u{fffd}😀"));
    assert!(parse(r#""\ud83d\u00""#).is_err());
}

#[test]
fn finds_the_id_of_a_message_that_does_not_parse() {
    let deep = format!(
        r#"{{"jsonrpc":"2.0","method":"tools/call","params":{}{},"id":3}}"#,
        "[".repeat(300),
        "]".repeat(300)
    );
    assert!(parse(&deep).is_err());
    assert_eq!(find_id(&deep), Some(Value::int(3)));
    assert_eq!(
        find_id(r#"{"id":"a,}\"b","params":{"x":"\q"}}"#),
        Some(Value::str("a,}\"b"))
    );
    assert_eq!(
        find_id(r#"{"params":{"id":1},"id":7,"#),
        Some(Value::int(7))
    );
    assert_eq!(find_id(r#"{"params":{"id":1}}"#), None);
    assert_eq!(find_id(r#"{"id":null}"#), None);
    assert_eq!(find_id(r#"{"id":{"x":1}}"#), None);
    assert_eq!(find_id(r#"{"id":1e309}"#), None);
    assert_eq!(find_id("[1]"), None);
    assert_eq!(find_id(r#"{"id":"#), None);
    assert_eq!(find_id("\u{feff}{\"id\":2}"), Some(Value::int(2)));
}

#[test]
fn skips_a_byte_order_mark() {
    assert_eq!(parse("\u{feff}{\"a\":1}").unwrap().to_json(), r#"{"a":1}"#);
    assert!(parse("{}\u{feff}").is_err());
}

#[test]
fn rejects_bad_input() {
    for bad in [
        "",
        "01",
        "1.",
        "-",
        "[1,]",
        "{\"a\"}",
        "\"\u{1}\"",
        "nul",
        "{} x",
        "NaN",
        "Infinity",
        "-Infinity",
        "1e309",
        "-1e309",
        "1e999999",
        "{\"id\":1e309}",
    ] {
        assert!(parse(bad).is_err(), "accepted {bad:?}");
    }
    for ok in [
        "1e308",
        "-1e308",
        "18446744073709551615",
        "-9223372036854775808",
        "0",
        "-0.0",
    ] {
        assert_eq!(parse(ok).unwrap().to_json(), ok, "rejected {ok:?}");
    }
}

#[test]
fn limits_depth() {
    let deep = "[".repeat(300) + &"]".repeat(300);
    assert!(parse(&deep).is_err());
}

#[test]
fn set_replaces_in_place() {
    let mut v = parse(r#"{"a":1,"b":2}"#).unwrap();
    v.set("a", Value::int(3));
    v.set("c", Value::Null);
    assert_eq!(v.to_json(), r#"{"a":3,"b":2,"c":null}"#);
}
