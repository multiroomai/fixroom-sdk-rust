//! Turning what an application logs into the JSON the API takes, at the
//! moment it is logged, never failing: a value that cannot be serialized
//! becomes a string saying so.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::BuildHasher;

use serde::Serialize;
use serde_json::{Map, Value};

/// Attributes of a record: a JSON object. Nested objects are flattened to
/// dotted keys by Fixroom.
pub type Attributes = Map<String, Value>;

const MAX_DEPTH: usize = 5;
const MAX_KEYS: usize = 50;
const MAX_ITEMS: usize = 50;
const MAX_STRING: usize = 8_192;

/// Any `Serialize` value as JSON. What cannot be serialized (a map with
/// non-string keys, a failing `Serialize` impl) becomes a string saying so,
/// because a logger must never fail.
pub fn value<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value)
        .unwrap_or_else(|error| Value::String(format!("[unserializable: {error}]")))
}

/// A value by its `Display`, for `key = %value` in the macros.
#[doc(hidden)]
pub fn display<T: fmt::Display + ?Sized>(value: &T) -> Value {
    Value::String(value.to_string())
}

/// A value by its `Debug`, for `key = ?value` in the macros.
#[doc(hidden)]
pub fn debug<T: fmt::Debug + ?Sized>(value: &T) -> Value {
    Value::String(format!("{value:?}"))
}

/// Caps a value as every Fixroom SDK does: strings at 8192 characters,
/// nesting at 5 levels, 50 keys or items per level. Object keys whose value
/// is `null` (a `None`) are left out, as JavaScript leaves out `undefined`.
pub(crate) fn normalize(value: Value) -> Value {
    normalize_at(value, 0)
}

fn normalize_at(value: Value, depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(truncate(text)),
        Value::Array(items) => {
            if depth >= MAX_DEPTH {
                return Value::String("[Array]".into());
            }
            Value::Array(
                items
                    .into_iter()
                    .take(MAX_ITEMS)
                    .map(|item| normalize_at(item, depth + 1))
                    .collect(),
            )
        }
        Value::Object(map) => {
            if depth >= MAX_DEPTH {
                return Value::String("[Object]".into());
            }
            Value::Object(normalize_map_at(map, depth))
        }
        other => other,
    }
}

/// An attributes object, itself at depth 0, its values one level down.
pub(crate) fn normalize_map(map: Attributes) -> Attributes {
    normalize_map_at(map, 0)
}

fn normalize_map_at(map: Attributes, depth: usize) -> Attributes {
    map.into_iter()
        .filter(|(_, value)| !value.is_null())
        .take(MAX_KEYS)
        .map(|(key, value)| (key, normalize_at(value, depth + 1)))
        .collect()
}

pub(crate) fn truncate(text: String) -> String {
    // Characters, not bytes: slicing bytes could cut a character in half.
    match text.char_indices().nth(MAX_STRING) {
        Some((cut, _)) => {
            let mut short = text[..cut].to_owned();
            short.push('…');
            short
        }
        None => text,
    }
}

/// What the logging functions take as attributes: `()`, a JSON object
/// (`serde_json::json!({ "order.id": 42 })`), a `serde_json::Map`, or pairs
/// (`[("order.id", 42)]`, a `Vec`, a `HashMap` or `BTreeMap`) whose values
/// convert into `serde_json::Value`.
pub trait IntoAttributes {
    /// The attributes as a JSON object.
    fn into_attributes(self) -> Attributes;
}

impl IntoAttributes for () {
    fn into_attributes(self) -> Attributes {
        Attributes::new()
    }
}

impl IntoAttributes for Attributes {
    fn into_attributes(self) -> Attributes {
        self
    }
}

impl IntoAttributes for &Attributes {
    fn into_attributes(self) -> Attributes {
        self.clone()
    }
}

/// An object is taken as is, `null` as no attributes, and anything else as
/// `{"value": …}`, so nothing is lost.
impl IntoAttributes for Value {
    fn into_attributes(self) -> Attributes {
        match self {
            Value::Object(map) => map,
            Value::Null => Attributes::new(),
            other => {
                let mut map = Attributes::new();
                map.insert("value".into(), other);
                map
            }
        }
    }
}

impl<T: IntoAttributes> IntoAttributes for Option<T> {
    fn into_attributes(self) -> Attributes {
        self.map(IntoAttributes::into_attributes)
            .unwrap_or_default()
    }
}

impl<K: Into<String>, V: Into<Value>, const N: usize> IntoAttributes for [(K, V); N] {
    fn into_attributes(self) -> Attributes {
        self.into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }
}

impl<K: Into<String>, V: Into<Value>> IntoAttributes for Vec<(K, V)> {
    fn into_attributes(self) -> Attributes {
        self.into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }
}

impl<K: Into<String>, V: Into<Value>, S: BuildHasher> IntoAttributes for HashMap<K, V, S> {
    fn into_attributes(self) -> Attributes {
        self.into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }
}

impl<K: Into<String>, V: Into<Value>> IntoAttributes for BTreeMap<K, V> {
    fn into_attributes(self) -> Attributes {
        self.into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn caps_strings_by_characters() {
        let long = "é".repeat(MAX_STRING + 10);
        let short = truncate(long);
        assert_eq!(short.chars().count(), MAX_STRING + 1);
        assert!(short.ends_with('…'));
        assert_eq!(truncate("ok".into()), "ok");
    }

    #[test]
    fn caps_depth_keys_and_items() {
        let deep =
            json!({ "a": { "b": { "c": { "d": { "e": { "f": 1 } } } } }, "list": [[[[[1]]]]] });
        let normalized = normalize_map(deep.into_attributes());
        assert_eq!(normalized["a"]["b"]["c"]["d"]["e"], json!("[Object]"));
        assert_eq!(normalized["list"][0][0][0][0], json!("[Array]"));

        let wide: Attributes = (0..80).map(|i| (format!("k{i:02}"), json!(i))).collect();
        assert_eq!(normalize_map(wide).len(), MAX_KEYS);
        let items = normalize(json!((0..80).collect::<Vec<_>>()));
        assert_eq!(items.as_array().unwrap().len(), MAX_ITEMS);
    }

    #[test]
    fn drops_nulls_and_converts_pairs() {
        let attrs = [("a", json!(1)), ("b", Value::Null)].into_attributes();
        assert_eq!(normalize_map(attrs), json!({ "a": 1 }).into_attributes());
        assert_eq!(
            json!(3).into_attributes(),
            json!({ "value": 3 }).into_attributes()
        );
        assert!(().into_attributes().is_empty());
    }

    #[test]
    fn unserializable_values_become_strings() {
        let mut map = HashMap::new();
        map.insert((1, 2), "x");
        assert!(value(&map).as_str().unwrap().starts_with("[unserializable"));
        assert_eq!(display(&1.5), json!("1.5"));
        assert_eq!(debug("a"), json!("\"a\""));
    }
}
