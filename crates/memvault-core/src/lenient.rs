//! Lenient numeric deserialization for host-supplied tool arguments.
//!
//! Some MCP hosts hand the server every JSON number in a tool call's
//! `arguments` as a JSON *string* — `top_k: 3` arrives as `"3"` — while the
//! advertised input schema still says `integer`. Strict serde then rejects the
//! whole call with `invalid type: string "3", expected usize`, so an optional
//! numeric argument becomes unusable and the caller has no way to pass it.
//!
//! The helpers here accept both spellings for the fields that opt in via
//! `#[serde(deserialize_with = ...)]`, so a stringified number degrades to the
//! value it obviously means instead of failing the call. They stay deliberately
//! narrow:
//!
//! - only opted-in fields change behavior; every other field remains strict,
//! - a real JSON number still takes the ordinary serde path,
//! - a string that is not a number is still an error (never a silent `0`),
//! - `null` still means "unset" for `Option` fields.
//!
//! The generated JSON Schema is untouched: `schemars` derives it from the
//! field's declared type, so hosts keep seeing `integer`/`number`.
//!
//! One serde rule to respect at every call site: a field carrying
//! `deserialize_with` loses serde's "a missing `Option` field is `None`"
//! behavior, so `Option` fields using [`option_number`] must also carry
//! `#[serde(default)]` or an absent argument becomes a hard error.

use std::fmt::Display;
use std::str::FromStr;

use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as DeError};
use serde_json::Value;

fn parse<T, E>(value: Value) -> Result<T, E>
where
    T: DeserializeOwned + FromStr,
    T::Err: Display,
    E: DeError,
{
    match value {
        Value::String(raw) => T::from_str(raw.trim())
            .map_err(|err| E::custom(format!("invalid numeric string {raw:?}: {err}"))),
        other => T::deserialize(other).map_err(E::custom),
    }
}

/// Accept a number or a numeric string for a required numeric field:
/// `#[serde(deserialize_with = "memvault_core::lenient::number")]`.
pub fn number<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + FromStr,
    T::Err: Display,
{
    parse::<T, D::Error>(Value::deserialize(deserializer)?)
}

/// Same as [`number`] for `Option<T>` fields — `null` stays `None`. Pair it
/// with `#[serde(default)]` so an absent field stays `None` too:
/// `#[serde(default, deserialize_with = "memvault_core::lenient::option_number")]`.
pub fn option_number<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + FromStr,
    T::Err: Display,
{
    match Option::<Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(value) => parse::<T, D::Error>(value).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Fixture {
        #[serde(deserialize_with = "super::number")]
        count: usize,
        #[serde(default, deserialize_with = "super::option_number")]
        ratio: Option<f64>,
        #[serde(default, deserialize_with = "super::option_number")]
        days: Option<i64>,
    }

    /// Pins the serde rule the module docs call out: `deserialize_with` on an
    /// `Option` field without `default` turns an absent argument into an error,
    /// so every `option_number` call site must carry `#[serde(default)]`.
    #[derive(Debug, Deserialize)]
    struct MissingDefaultFixture {
        #[serde(deserialize_with = "super::option_number")]
        #[allow(dead_code)]
        days: Option<i64>,
    }

    fn fixture(value: serde_json::Value) -> Result<Fixture, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn plain_numbers_still_parse() {
        let parsed = fixture(json!({"count": 3, "ratio": 0.5, "days": -7})).unwrap();
        assert_eq!(
            parsed,
            Fixture {
                count: 3,
                ratio: Some(0.5),
                days: Some(-7),
            }
        );
    }

    #[test]
    fn stringified_numbers_parse() {
        let parsed = fixture(json!({"count": "3", "ratio": "0.5", "days": "-7"})).unwrap();
        assert_eq!(
            parsed,
            Fixture {
                count: 3,
                ratio: Some(0.5),
                days: Some(-7),
            }
        );
    }

    #[test]
    fn stringified_numbers_tolerate_surrounding_whitespace() {
        let parsed = fixture(json!({"count": " 12 ", "ratio": " 0.25", "days": " 9 "})).unwrap();
        assert_eq!(parsed.count, 12);
        assert_eq!(parsed.ratio, Some(0.25));
        assert_eq!(parsed.days, Some(9));
    }

    #[test]
    fn integer_fields_reject_fractional_strings() {
        assert!(fixture(json!({"count": "4.5"})).is_err());
        // An integral float spelling is not an integer literal; a bridge that
        // stringifies JSON numbers emits "4", never "4.0".
        assert!(fixture(json!({"count": "4.0"})).is_err());
        assert_eq!(fixture(json!({"count": "4"})).unwrap().count, 4);
    }

    #[test]
    fn option_field_without_default_requires_the_key() {
        let err = serde_json::from_value::<MissingDefaultFixture>(json!({}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("missing field"), "{err}");
        assert!(
            serde_json::from_value::<MissingDefaultFixture>(json!({"days": "3"})).is_ok(),
            "a present value must still parse"
        );
    }

    #[test]
    fn absent_and_null_optionals_stay_none() {
        let parsed = fixture(json!({"count": 1})).unwrap();
        assert_eq!(parsed.ratio, None);
        assert_eq!(parsed.days, None);

        let parsed = fixture(json!({"count": 1, "ratio": null, "days": null})).unwrap();
        assert_eq!(parsed.ratio, None);
        assert_eq!(parsed.days, None);
    }

    #[test]
    fn non_numeric_strings_are_errors_not_zeros() {
        let err = fixture(json!({"count": "abc"})).unwrap_err().to_string();
        assert!(err.contains("invalid numeric string"), "{err}");

        assert!(fixture(json!({"count": 1, "ratio": "high"})).is_err());
        assert!(fixture(json!({"count": 1, "days": ""})).is_err());
    }

    #[test]
    fn negative_and_out_of_range_values_still_fail() {
        assert!(fixture(json!({"count": "-1"})).is_err());
        assert!(fixture(json!({"count": 1, "days": "9.5"})).is_err());
    }

    #[test]
    fn required_numeric_field_rejects_null_and_wrong_types() {
        assert!(fixture(json!({"count": null})).is_err());
        assert!(fixture(json!({"count": true})).is_err());
        assert!(fixture(json!({"count": [3]})).is_err());
    }
}
