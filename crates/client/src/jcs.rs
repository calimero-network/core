//! RFC 8785 canonical JSON of an answer, the bytes a receipt hashes, written in one pass over
//! the parsed value: byte for byte what `serde_json_canonicalizer` writes, which buffers every
//! object value and parses every key again.
//!
//! Spec: [Receipts](https://calimero-network.github.io/core/protocol/tee-attestation/#receipts).

use std::io::{self, Write};

use serde_json::Value;

const MAX_EXACT_INTEGER: u64 = 1 << 53; // a double holds every integer up to here

pub(crate) fn to_vec(value: &Value) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    write(value, &mut out)?;
    Ok(out)
}

fn write(value: &Value, out: &mut Vec<u8>) -> io::Result<()> {
    match value {
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            // RFC 8785 orders names by UTF-16 code units, which is not the order of their UTF-8.
            fields.sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push(b'{');
            for (i, (name, field)) in fields.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, name)?;
                out.push(b':');
                write(field, out)?;
            }
            out.push(b'}');
        }
        // Every other number is written as the double nearest to it, in ECMAScript's form.
        Value::Number(n) => match n.as_i64() {
            Some(i) if i.unsigned_abs() <= MAX_EXACT_INTEGER => write!(out, "{i}")?,
            _ => serde_json_canonicalizer::to_writer(n, out)?,
        },
        Value::Null | Value::Bool(_) | Value::String(_) => serde_json::to_writer(out, value)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::{Map, Number};

    use super::*;

    fn assert_same(value: &Value) {
        assert_eq!(
            String::from_utf8(to_vec(value).unwrap()).unwrap(),
            String::from_utf8(serde_json_canonicalizer::to_vec(value).unwrap()).unwrap(),
        );
    }

    #[test]
    fn hard_cases_match_the_reference_and_the_expected_bytes() {
        for (answer, canonical) in [
            // Numbers.
            ("1.0", "1"),
            ("1e3", "1000"),
            ("-0", "0"),
            ("-0.0", "0"),
            ("9007199254740991", "9007199254740991"),
            ("9007199254740993", "9007199254740992"),
            ("-9007199254740993", "-9007199254740992"),
            ("9223372036854775807", "9223372036854776000"),
            ("-9223372036854775808", "-9223372036854776000"),
            ("18446744073709551615", "18446744073709552000"),
            ("100000000000000000000", "100000000000000000000"),
            ("1e21", "1e+21"),
            ("0.000001", "0.000001"),
            ("1e-7", "1e-7"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            // Whitespace, nesting, empties.
            (" [ 1 , { } , [ ] , null , true ] ", "[1,{},[],null,true]"),
            // Key order, a repeated key (the last value holds), order by UTF-16 code units.
            (
                r#"{"b":{"d":1,"c":2},"a":3}"#,
                r#"{"a":3,"b":{"c":2,"d":1}}"#,
            ),
            (r#"{"a":1,"b":2,"a":3}"#, r#"{"a":3,"b":2}"#),
            (r#"{"10":1,"9":2,"":3}"#, r#"{"":3,"10":1,"9":2}"#),
            (
                "{\"\u{fb33}\":1,\"\u{1f600}\":2}",
                "{\"\u{1f600}\":2,\"\u{fb33}\":1}",
            ),
            (r#"{"\n":1,"\u0041":2,"\"":3}"#, r#"{"\n":1,"\"":3,"A":2}"#),
            // String escapes.
            (
                r#""\/\u0008\u000c\u000a\u000d\u0009\u001F\u007f\u00e9\ud83d\ude00\\\"""#,
                "\"/\\b\\f\\n\\r\\t\\u001f\u{7f}\u{e9}\u{1f600}\\\\\\\"\"",
            ),
        ] {
            let value: Value = serde_json::from_str(answer).unwrap();
            assert_same(&value);
            assert_eq!(
                String::from_utf8(to_vec(&value).unwrap()).unwrap(),
                canonical,
                "{answer}"
            );
        }
    }

    #[test]
    fn the_deepest_answer_that_parses_matches_the_reference() {
        let nested = |depth: usize| {
            let text = format!("{}{}", r#"{"a":"#.repeat(depth), "}".repeat(depth));
            serde_json::from_str::<Value>(&text.replacen(":}", ":1}", 1))
        };
        assert_same(&nested(127).unwrap());
        assert!(nested(128).is_err());
    }

    /// Text with the characters that are escaped, or that UTF-8 and UTF-16 order differently.
    fn text() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                any::<char>(),
                proptest::char::range('\0', '\u{7f}'),
                proptest::char::range('\u{d7f0}', '\u{d7ff}'),
                proptest::char::range('\u{e000}', '\u{10010}'),
            ],
            0..6,
        )
        .prop_map(String::from_iter)
    }

    fn answer() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<u64>().prop_map(Value::from),
            ((1_i64 << 53) - 4..(1_i64 << 53) + 4).prop_map(Value::from),
            (-1000_i32..1000).prop_map(|n| Value::from(f64::from(n) / 8.0)),
            any::<f64>().prop_map(|n| Number::from_f64(n).map_or(Value::Null, Value::Number)),
            text().prop_map(Value::from),
        ];
        leaf.prop_recursive(5, 64, 8, |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..8).prop_map(Value::from),
                proptest::collection::vec((text(), inner), 0..8)
                    .prop_map(|fields| Value::Object(Map::from_iter(fields))),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn any_answer_is_written_as_the_reference_writes_it(value in answer()) {
            let ours = to_vec(&value).unwrap();
            prop_assert_eq!(ours, serde_json_canonicalizer::to_vec(&value).unwrap());
        }
    }
}
