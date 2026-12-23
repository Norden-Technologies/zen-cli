//! Byte-exact reimplementation of Python's `json.dumps` output conventions.
//!
//! The legacy zen-mcp Python server emits JSON with `ensure_ascii=True` (the default)
//! and either `separators=(",", ":")` (the JSON-RPC wire form) or `indent=2`
//! (the human-readable text inside MCP tool results). A Rust port that wants
//! byte-identical transcripts must reproduce those conventions exactly:
//!
//! * non-ASCII characters are escaped as `\uXXXX` (UTF-16 surrogate pairs for
//!   code points above `U+FFFF`), and everything outside `U+0020..=U+007E` is
//!   escaped;
//! * object keys keep their insertion order (requires serde_json's
//!   `preserve_order` feature);
//! * floats use Python's `repr` style (`1e+20`, `1e-07`, `1.0`), not Rust's.
//!
//! ```
//! use serde_json::json;
//! use zen_cli::pyjson::{to_compact, to_pretty};
//!
//! let value = json!({"a": 1, "b": [true, null]});
//! assert_eq!(to_compact(&value), r#"{"a":1,"b":[true,null]}"#);
//! assert_eq!(to_pretty(&value), "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null\n  ]\n}");
//! ```

use serde_json::Value;

/// Output layout, mirroring the two `json.dumps` call styles used by the
/// legacy server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// `separators=(",", ":")` -- the JSON-RPC wire form.
    Compact,
    /// `indent=2` -- the text embedded in MCP tool results.
    Indented,
}

/// Serialize `value` like `json.dumps(value, separators=(",", ":"))`.
pub fn to_compact(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, Layout::Compact, &mut out);
    out
}

/// Serialize `value` like `json.dumps(value, indent=2)`.
pub fn to_pretty(value: &Value) -> String {
    let mut out = String::new();
    write_value(value, Layout::Indented, &mut out);
    out
}

/// Serialize `value` into `out` with the requested layout.
pub fn write_value(value: &Value, layout: Layout, out: &mut String) {
    write_at(value, layout, 0, out);
}

fn write_at(value: &Value, layout: Layout, depth: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&format_number(number)),
        Value::String(text) => escape_string(text, out),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                newline_indent(layout, depth + 1, out);
                write_at(item, layout, depth + 1, out);
            }
            newline_indent(layout, depth, out);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                newline_indent(layout, depth + 1, out);
                escape_string(key, out);
                out.push(':');
                if layout == Layout::Indented {
                    out.push(' ');
                }
                write_at(item, layout, depth + 1, out);
            }
            newline_indent(layout, depth, out);
            out.push('}');
        }
    }
}

fn newline_indent(layout: Layout, depth: usize, out: &mut String) {
    match layout {
        Layout::Compact => {}
        Layout::Indented => {
            out.push('\n');
            for _ in 0..depth {
                out.push_str("  ");
            }
        }
    }
}

/// Escape a string the way Python's `ensure_ascii=True` encoder does.
fn escape_string(text: &str, out: &mut String) {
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
            ch if (ch as u32) < 0x20 || (ch as u32) > 0x7e => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn format_number(number: &serde_json::Number) -> String {
    if number.is_f64() {
        format_f64(number.as_f64().unwrap_or_default())
    } else {
        number.to_string()
    }
}

/// Format an `f64` the way Python's `repr` does: shortest round-trip digits
/// with an explicit exponent sign and at least two exponent digits.
pub fn format_f64(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_string();
    }
    let raw = format!("{value:?}");
    match raw.split_once(['e', 'E']) {
        None => raw,
        Some((mantissa, exponent)) => {
            let exponent: i32 = exponent.parse().unwrap_or_default();
            let sign = if exponent < 0 { '-' } else { '+' };
            format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    /// Expected strings were produced with Python 3.13 `json.dumps`.
    #[test]
    fn matches_python_indented_output() {
        let value = json!({"a": 1, "b": [true, null, 1.5], "c": {"d": "é\n"}, "e": []});
        assert_eq!(
            to_pretty(&value),
            "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null,\n    1.5\n  ],\n  \"c\": {\n    \"d\": \"\\u00e9\\n\"\n  },\n  \"e\": []\n}"
        );
    }

    #[test]
    fn matches_python_compact_output() {
        let value = json!({"a": 1, "b": {"c": [1, 2]}});
        assert_eq!(to_compact(&value), r#"{"a":1,"b":{"c":[1,2]}}"#);
    }

    #[test]
    fn escapes_non_ascii_like_python() {
        assert_eq!(to_compact(&json!("café ☕")), r#""caf\u00e9 \u2615""#);
        assert_eq!(
            to_compact(&json!("𝄞 and 漢字")),
            r#""\ud834\udd1e and \u6f22\u5b57""#
        );
    }

    #[test]
    fn escapes_control_and_del_characters() {
        assert_eq!(
            to_compact(&json!("line\nbreak\t\"quote\"\\backslash\u{1}\u{7f}\u{c}")),
            r#""line\nbreak\t\"quote\"\\backslash\u0001\u007f\f""#
        );
    }

    #[test]
    fn formats_floats_like_python_repr() {
        assert_eq!(format_f64(1e20), "1e+20");
        assert_eq!(format_f64(1e-7), "1e-07");
        assert_eq!(format_f64(1.5e-8), "1.5e-08");
        assert_eq!(format_f64(1e16), "1e+16");
        assert_eq!(format_f64(1e-5), "1e-05");
        assert_eq!(format_f64(1.0), "1.0");
        assert_eq!(format_f64(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_f64(-0.0), "-0.0");
        assert_eq!(format_f64(1234567890123456.0), "1234567890123456.0");
        assert_eq!(format_f64(f64::INFINITY), "Infinity");
        assert_eq!(format_f64(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(format_f64(f64::NAN), "NaN");
    }

    #[test]
    fn nested_empty_containers() {
        assert_eq!(
            to_pretty(&json!([[], {}, "", {"k": []}])),
            "[\n  [],\n  {},\n  \"\",\n  {\n    \"k\": []\n  }\n]"
        );
    }

    #[test]
    fn scalars_have_no_indentation() {
        assert_eq!(to_pretty(&json!(42)), "42");
        assert_eq!(to_pretty(&json!(null)), "null");
        assert_eq!(to_pretty(&json!("x")), "\"x\"");
    }

    proptest::proptest! {
        #[test]
        fn round_trips_through_serde(value in any_json()) {
            let compact = to_compact(&value);
            let parsed: serde_json::Value = serde_json::from_str(&compact).unwrap();
            prop_assert_eq!(&parsed, &value);
            let pretty = to_pretty(&value);
            let parsed: serde_json::Value = serde_json::from_str(&pretty).unwrap();
            prop_assert_eq!(&parsed, &value);
        }

        #[test]
        fn compact_output_is_pure_ascii(value in any_json()) {
            prop_assert!(to_compact(&value).is_ascii());
        }
    }

    fn any_json() -> impl proptest::strategy::Strategy<Value = serde_json::Value> {
        use proptest::prelude::*;
        let leaf = prop_oneof![
            Just(serde_json::Value::Null),
            any::<bool>().prop_map(serde_json::Value::Bool),
            any::<i64>().prop_map(|n| serde_json::Value::Number(n.into())),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| {
                    serde_json::Value::Number(serde_json::Number::from_f64(f).unwrap())
                }),
            ".*".prop_map(serde_json::Value::String),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
                proptest::collection::vec((".{0,6}", inner), 0..6).prop_map(|entries| {
                    serde_json::Value::Object(entries.into_iter().collect())
                }),
            ]
        })
    }
}
