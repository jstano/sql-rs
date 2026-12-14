//! JSON values (feature `json`).
//!
//! JSON has no [`Value`] variant: a document is [`Value::Text`] holding its serialised
//! form, which every backend already binds (PostgreSQL adapts text to a `json` or `jsonb`
//! parameter, SQL Server and SQLite store it as text) and which PostgreSQL `json` and
//! `jsonb` columns are read as. Reading therefore needs no change in the backends, and a
//! `String` can still be read from a JSON column.
//!
//! * [`serde_json::Value`] converts both ways (`None` binds as a typed text NULL).
//! * [`Json<T>`] reads any `DeserializeOwned` type. Serialising `T` can fail, and `From`
//!   cannot, so it does not implement `Into<Value>`: use [`Json::to_value`], or
//!   `Value::try_from(Json(x))`, which return the serialisation error.

use crate::{Error, NullKind, Result, Value, ValueType};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// A column holding JSON, as `T`. See the module docs.
///
/// ```ignore
/// db.update("insert into docs (body) values (:body)")
///     .param("body", Json(&doc).to_value()?)
///     .execute().await?;
/// let Json(doc): Json<Doc> = db.query_scalar("select body from docs").fetch_one().await?;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Json<T>(pub T);

impl<T: Serialize> Json<T> {
    /// The document as a bindable value; fails when `T` cannot be serialised (a map with
    /// non-string keys, or a `Serialize` impl that returns an error).
    pub fn to_value(&self) -> Result<Value> {
        serde_json::to_string(&self.0)
            .map(Value::Text)
            .map_err(Error::driver)
    }
}

impl<T: Serialize> TryFrom<Json<T>> for Value {
    type Error = Error;

    fn try_from(json: Json<T>) -> Result<Self> {
        json.to_value()
    }
}

impl From<serde_json::Value> for Value {
    fn from(v: serde_json::Value) -> Self {
        // Serialising a `serde_json::Value` cannot fail: every key is a string.
        Value::Text(v.to_string())
    }
}

impl From<&serde_json::Value> for Value {
    fn from(v: &serde_json::Value) -> Self {
        Value::Text(v.to_string())
    }
}

impl ValueType for serde_json::Value {
    const NULL: Value = Value::TypedNull(NullKind::Text);
}

impl ValueType for &serde_json::Value {
    const NULL: Value = Value::TypedNull(NullKind::Text);
}

fn parse<T: DeserializeOwned>(value: &Value, to: &'static str) -> Result<T> {
    match value {
        Value::Text(s) => serde_json::from_str(s).ok(),
        Value::Bytes(b) => serde_json::from_slice(b).ok(),
        _ => None,
    }
    .ok_or_else(|| Error::conversion(value, to))
}

/// Parses text (what JSON columns are read as). Fails for a value that is not valid JSON.
impl TryFrom<Value> for serde_json::Value {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        parse(&value, "serde_json::Value")
    }
}

impl<T: DeserializeOwned> TryFrom<Value> for Json<T> {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        parse(&value, "Json<T>").map(Json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn json_values_are_text() {
        let doc = json!({"a": [1, 2, {"b": null}]});
        let v = Value::from(doc.clone());
        assert_eq!(v, Value::Text(r#"{"a":[1,2,{"b":null}]}"#.into()));
        assert_eq!(Value::from(&doc), v);
        assert_eq!(serde_json::Value::try_from(v).unwrap(), doc);
        assert_eq!(
            serde_json::Value::try_from(Value::Bytes(b"[1]".to_vec())).unwrap(),
            json!([1])
        );
        assert!(serde_json::Value::try_from(Value::Text("{".into())).is_err());
        assert!(serde_json::Value::try_from(Value::I32(1)).is_err());
        assert_eq!(
            Value::from(None::<serde_json::Value>),
            Value::TypedNull(NullKind::Text)
        );
        assert_eq!(
            Value::from(None::<&serde_json::Value>),
            Value::TypedNull(NullKind::Text)
        );
    }

    #[test]
    fn typed_wrapper_serialises_fallibly() {
        let v = Json(vec![1, 2]).to_value().unwrap();
        assert_eq!(v, Value::Text("[1,2]".into()));
        assert_eq!(
            Value::try_from(Json(("a", 1))).unwrap(),
            Value::Text(r#"["a",1]"#.into())
        );
        assert_eq!(Json::<Vec<i32>>::try_from(v).unwrap(), Json(vec![1, 2]));
        assert!(Json::<Vec<i32>>::try_from(Value::Text("[\"x\"]".into())).is_err());
        // Non-string map keys cannot be serialised.
        let bad = Json(BTreeMap::from([((1, 2), 3)]));
        assert!(bad.to_value().is_err());
        assert!(
            Option::<Json<i32>>::try_from(Value::Null)
                .unwrap()
                .is_none()
        );
    }
}
