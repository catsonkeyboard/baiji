//! Strict JSON for machine-checked evidence. Duplicate object fields must not
//! be collapsed into an apparently valid answer or assertion.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Json).map(Self)
    }
}

struct Json;
impl<'de> Visitor<'de> for Json {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("one JSON value with unique keys")
    }

    fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
        Ok(b.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_f64<E: Error>(self, n: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid number"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            values.push(v);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut obj = serde_json::Map::new();
        while let Some((k, Unique(v))) = map.next_entry::<String, Unique>()? {
            if obj.insert(k, v).is_some() {
                return Err(A::Error::custom("duplicate JSON key"));
            }
        }
        Ok(Value::Object(obj))
    }
}

/// Parse one UTF-8 JSON document with no duplicate fields, including nested objects.
pub fn parse_unique_json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Unique>(bytes).map(|u| u.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn evidence_rejects_ambiguous_keys_and_extra_documents() {
        assert!(parse_unique_json(br#"[{"yes":false,"y\u0065s":true}]"#).is_err());
        assert!(parse_unique_json(b"true false").is_err());
        assert_eq!(
            parse_unique_json(br#"{"ok":[true, null, -2, 1.5]}"#).unwrap(),
            serde_json::json!({"ok":[true,null,-2,1.5]})
        );
    }
}
