use crate::{Error, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use uuid::Uuid;

/// A database-agnostic value, used both for bound parameters and for result columns.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    I16(i16),
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    Decimal(Decimal),
    Text(String),
    Bytes(Vec<u8>),
    Date(NaiveDate),
    Time(NaiveTime),
    DateTime(NaiveDateTime),
    DateTimeUtc(DateTime<Utc>),
    Uuid(Uuid),
    /// A collection; expands to `?, ?, ?` in an `in (:name)` clause.
    List(Vec<Value>),
}

macro_rules! impl_from {
    ($($ty:ty => $variant:ident),* $(,)?) => {$(
        impl From<$ty> for Value {
            fn from(v: $ty) -> Self { Value::$variant(v.into()) }
        }
    )*};
}

impl_from! {
    bool => Bool, i16 => I16, i32 => I32, i64 => I64, f32 => F32, f64 => F64,
    Decimal => Decimal, String => Text, &str => Text, &String => Text, Vec<u8> => Bytes, &[u8] => Bytes,
    NaiveDate => Date, NaiveTime => Time, NaiveDateTime => DateTime,
    DateTime<Utc> => DateTimeUtc, Uuid => Uuid,
}

impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Value::I64(v.into())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::List(v.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value> + Clone> From<&[T]> for Value {
    fn from(v: &[T]) -> Self {
        Value::List(v.iter().cloned().map(Into::into).collect())
    }
}

/// Conversion from a result [`Value`] into a Rust type.
pub trait FromValue: Sized {
    fn from_value(value: Value) -> Result<Self>;
}

impl FromValue for Value {
    fn from_value(value: Value) -> Result<Self> {
        Ok(value)
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            v => T::from_value(v).map(Some),
        }
    }
}

fn to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::I16(v) => Some((*v).into()),
        Value::I32(v) => Some((*v).into()),
        Value::I64(v) => Some(*v),
        Value::Decimal(d) if d.fract().is_zero() => d.to_i64(),
        _ => None,
    }
}

macro_rules! impl_from_value_int {
    ($($ty:ty),*) => {$(
        impl FromValue for $ty {
            fn from_value(value: Value) -> Result<Self> {
                to_i64(&value)
                    .and_then(|v| <$ty>::try_from(v).ok())
                    .ok_or_else(|| Error::conversion(&value, stringify!($ty)))
            }
        }
    )*};
}
impl_from_value_int!(i16, i32, i64, u32);

impl FromValue for bool {
    /// Accepts native booleans, `0`/`1`, and the text forms `Y`/`N`, `Yes`/`No`,
    /// `T`/`F`, `true`/`false` (case-insensitive), so every [`crate::BooleanMode`]
    /// reads back correctly.
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Bool(b) => Ok(*b),
            Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" | "t" | "true" | "1" => Ok(true),
                "n" | "no" | "f" | "false" | "0" => Ok(false),
                _ => Err(Error::conversion(&value, "bool")),
            },
            other => match to_i64(other) {
                Some(0) => Ok(false),
                Some(1) => Ok(true),
                _ => Err(Error::conversion(&value, "bool")),
            },
        }
    }
}

impl FromValue for f64 {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::F64(v) => Ok(*v),
            Value::F32(v) => Ok((*v).into()),
            Value::Decimal(d) => d.to_f64(),
            other => to_i64(other).map(|v| v as f64),
        }
        .ok_or_else(|| Error::conversion(&value, "f64"))
    }
}

impl FromValue for f32 {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::F32(v) => Ok(v),
            other => f64::from_value(other).map(|v| v as f32),
        }
    }
}

impl FromValue for Decimal {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Decimal(d) => Ok(*d),
            Value::F64(v) => Decimal::try_from(*v).ok(),
            Value::F32(v) => Decimal::try_from(*v).ok(),
            other => to_i64(other).map(Decimal::from),
        }
        .ok_or_else(|| Error::conversion(&value, "Decimal"))
    }
}

macro_rules! impl_from_value_exact {
    ($($ty:ty => $variant:ident),*) => {$(
        impl FromValue for $ty {
            fn from_value(value: Value) -> Result<Self> {
                match value {
                    Value::$variant(v) => Ok(v),
                    other => Err(Error::conversion(&other, stringify!($ty))),
                }
            }
        }
    )*};
}
impl_from_value_exact!(
    String => Text, Vec<u8> => Bytes, NaiveDate => Date, NaiveTime => Time,
    NaiveDateTime => DateTime, DateTime<Utc> => DateTimeUtc, Uuid => Uuid
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_convert_with_range_checks() {
        assert_eq!(i32::from_value(Value::I64(5)).unwrap(), 5);
        assert!(i16::from_value(Value::I64(70_000)).is_err());
        assert_eq!(i64::from_value(Value::Decimal(Decimal::new(42, 0))).unwrap(), 42);
        assert!(i64::from_value(Value::Decimal(Decimal::new(425, 1))).is_err());
    }

    #[test]
    fn booleans_read_every_mode() {
        for (v, expected) in [
            (Value::Bool(true), true),
            (Value::Text("Y".into()), true),
            (Value::Text("No".into()), false),
            (Value::I32(1), true),
            (Value::I16(0), false),
        ] {
            assert_eq!(bool::from_value(v).unwrap(), expected);
        }
        assert!(bool::from_value(Value::Text("maybe".into())).is_err());
    }

    #[test]
    fn options_and_lists() {
        assert_eq!(Option::<i32>::from_value(Value::Null).unwrap(), None);
        assert_eq!(Value::from(None::<i32>), Value::Null);
        assert_eq!(Value::from(vec![1_i64, 2]), Value::List(vec![Value::I64(1), Value::I64(2)]));
        assert_eq!(Value::from(vec![1_u8, 2]), Value::List(vec![]).clone_bytes_hint());
    }

    impl Value {
        fn clone_bytes_hint(&self) -> Value {
            Value::Bytes(vec![1, 2])
        }
    }
}
