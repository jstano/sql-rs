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
    /// A collection; expands to `$1, $2, $3` in an `in (:name)` clause.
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
    Decimal => Decimal, String => Text, &str => Text, &String => Text,
    Vec<u8> => Bytes, &[u8] => Bytes,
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

/// Collections bind as lists and expand in `in (:name)`. `Vec<u8>` is a byte string
/// (there is deliberately no `From<u8> for Value`).
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::List(v.into_iter().map(Into::into).collect())
    }
}

impl<T> TryFrom<Value> for Option<T>
where
    T: TryFrom<Value, Error = Error>,
{
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            v => T::try_from(v).map(Some),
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

macro_rules! impl_try_from_int {
    ($($ty:ty),*) => {$(
        impl TryFrom<Value> for $ty {
            type Error = Error;

            fn try_from(value: Value) -> Result<Self> {
                to_i64(&value)
                    .and_then(|v| <$ty>::try_from(v).ok())
                    .ok_or_else(|| Error::conversion(&value, stringify!($ty)))
            }
        }
    )*};
}
impl_try_from_int!(i16, i32, i64, u32);

/// Accepts native booleans, `0`/`1`, and the text forms `Y`/`N`, `Yes`/`No`,
/// `T`/`F`, `true`/`false` (case-insensitive), so every [`crate::BooleanMode`]
/// reads back correctly.
impl TryFrom<Value> for bool {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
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

impl TryFrom<Value> for f64 {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        match &value {
            Value::F64(v) => Some(*v),
            Value::F32(v) => Some((*v).into()),
            Value::Decimal(d) => d.to_f64(),
            other => to_i64(other).map(|v| v as f64),
        }
        .ok_or_else(|| Error::conversion(&value, "f64"))
    }
}

impl TryFrom<Value> for f32 {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        match value {
            Value::F32(v) => Ok(v),
            other => f64::try_from(other).map(|v| v as f32),
        }
    }
}

impl TryFrom<Value> for Decimal {
    type Error = Error;

    fn try_from(value: Value) -> Result<Self> {
        match &value {
            Value::Decimal(d) => Some(*d),
            Value::F64(v) => Decimal::try_from(*v).ok(),
            Value::F32(v) => Decimal::try_from(*v).ok(),
            Value::Text(s) => s.parse().ok(),
            other => to_i64(other).map(Decimal::from),
        }
        .ok_or_else(|| Error::conversion(&value, "Decimal"))
    }
}

macro_rules! impl_try_from_exact {
    ($($ty:ty => $variant:ident),*) => {$(
        impl TryFrom<Value> for $ty {
            type Error = Error;

            fn try_from(value: Value) -> Result<Self> {
                match value {
                    Value::$variant(v) => Ok(v),
                    other => Err(Error::conversion(&other, stringify!($ty))),
                }
            }
        }
    )*};
}
impl_try_from_exact!(String => Text, Vec<u8> => Bytes);

/// Reads the native variant, or parses text (how SQLite stores these types).
macro_rules! impl_try_from_or_parse {
    ($($ty:ty => $variant:ident, $parse:expr;)*) => {$(
        impl TryFrom<Value> for $ty {
            type Error = Error;

            fn try_from(value: Value) -> Result<Self> {
                let parse: fn(&str) -> Option<$ty> = $parse;
                match &value {
                    Value::$variant(v) => Some(*v),
                    Value::Text(s) => parse(s),
                    _ => None,
                }
                .ok_or_else(|| Error::conversion(&value, stringify!($ty)))
            }
        }
    )*};
}

fn parse_date_time(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%F %T%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%FT%T%.f"))
        .ok()
}

impl_try_from_or_parse! {
    NaiveDate => Date, |s| s.parse().ok();
    NaiveTime => Time, |s| s.parse().ok();
    NaiveDateTime => DateTime, parse_date_time;
    // Text without an offset is UTC, as in SQLite's date functions.
    DateTime<Utc> => DateTimeUtc, |s| {
        DateTime::parse_from_rfc3339(s)
            .map(|t| t.to_utc())
            .ok()
            .or_else(|| parse_date_time(s).map(|t| t.and_utc()))
    };
    Uuid => Uuid, |s| s.parse().ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_convert_with_range_checks() {
        assert_eq!(i32::try_from(Value::I64(5)).unwrap(), 5);
        assert!(i16::try_from(Value::I64(70_000)).is_err());
        assert_eq!(
            i64::try_from(Value::Decimal(Decimal::new(42, 0))).unwrap(),
            42
        );
        assert!(i64::try_from(Value::Decimal(Decimal::new(425, 1))).is_err());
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
            assert_eq!(bool::try_from(v).unwrap(), expected);
        }
        assert!(bool::try_from(Value::Text("maybe".into())).is_err());
    }

    #[test]
    fn text_parses_into_dates_times_uuids_and_decimals() {
        let text = |s: &str| Value::Text(s.into());
        let at = DateTime::<Utc>::try_from(text("2026-01-02 03:04:05.5")).unwrap();
        assert_eq!(at.to_rfc3339(), "2026-01-02T03:04:05.500+00:00");
        assert_eq!(
            DateTime::<Utc>::try_from(text("2026-01-02T05:04:05.5+02:00")).unwrap(),
            at
        );
        assert_eq!(
            NaiveDateTime::try_from(text("2026-01-02T03:04:05.5")).unwrap(),
            at.naive_utc()
        );
        assert_eq!(
            NaiveDate::try_from(text("2026-01-02")).unwrap(),
            at.date_naive()
        );
        assert_eq!(NaiveTime::try_from(text("03:04:05.5")).unwrap(), at.time());
        assert_eq!(
            Uuid::try_from(text(&Uuid::nil().to_string())).unwrap(),
            Uuid::nil()
        );
        assert_eq!(
            Decimal::try_from(text("1.50")).unwrap(),
            Decimal::new(150, 2)
        );
        assert!(NaiveDate::try_from(text("soon")).is_err());
    }

    #[test]
    fn options_lists_and_bytes() {
        assert_eq!(Option::<i32>::try_from(Value::Null).unwrap(), None);
        assert_eq!(Value::from(None::<i32>), Value::Null);
        assert_eq!(
            Value::from(vec![1_i64, 2]),
            Value::List(vec![Value::I64(1), Value::I64(2)])
        );
        assert_eq!(Value::from(vec![1_u8, 2]), Value::Bytes(vec![1, 2]));
        assert_eq!(
            Value::from(vec!["a", "b"]),
            Value::List(vec![Value::Text("a".into()), Value::Text("b".into())])
        );
    }
}
