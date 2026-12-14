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
    /// A collection bound as ONE parameter (PostgreSQL arrays: `= any(:ids)`), unlike
    /// [`Value::List`], which expands to one placeholder per element. Build it with
    /// [`Array`]. SQL Server and SQLite do not support it.
    Array(Vec<Value>),
    /// A NULL that remembers its SQL type. `None::<T>` binds as this, because SQL Server
    /// will not convert an untyped (nvarchar) NULL to `varbinary` and other types.
    /// [`Value::Null`] stays the untyped NULL (what result rows contain).
    TypedNull(NullKind),
}

/// The SQL type of a [`Value::TypedNull`]; one entry per scalar [`Value`] variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NullKind {
    Bool,
    I16,
    I32,
    I64,
    F32,
    F64,
    Decimal,
    Text,
    Bytes,
    Date,
    Time,
    DateTime,
    DateTimeUtc,
    Uuid,
    Array,
}

/// A type that knows what NULL of its SQL type looks like, so `Option<T>` can bind
/// `None` as a typed NULL. Implemented for every type with `Into<Value>` in this crate.
///
/// A user type with only `impl From<MyType> for Value` must also write
/// `impl ValueType for MyType {}` to be usable as `Option<MyType>`; the default is the
/// untyped [`Value::Null`].
pub trait ValueType: Into<Value> {
    /// The value `None::<Self>` binds as.
    const NULL: Value = Value::Null;
}

impl Value {
    /// The variant name, without the contents (so it is safe to log). Bytes and lists
    /// also report their size.
    /// True for [`Value::Null`] and every [`Value::TypedNull`].
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null | Value::TypedNull(_))
    }

    pub(crate) fn kind(&self) -> String {
        match self {
            Value::Null => "Null".into(),
            Value::Bool(_) => "Bool".into(),
            Value::I16(_) => "I16".into(),
            Value::I32(_) => "I32".into(),
            Value::I64(_) => "I64".into(),
            Value::F32(_) => "F32".into(),
            Value::F64(_) => "F64".into(),
            Value::Decimal(_) => "Decimal".into(),
            Value::Text(_) => "Text".into(),
            Value::Bytes(b) => format!("Bytes({} bytes)", b.len()),
            Value::Date(_) => "Date".into(),
            Value::Time(_) => "Time".into(),
            Value::DateTime(_) => "DateTime".into(),
            Value::DateTimeUtc(_) => "DateTimeUtc".into(),
            Value::Uuid(_) => "Uuid".into(),
            Value::List(l) => format!("List({} items)", l.len()),
            Value::Array(a) => format!("Array({} items)", a.len()),
            Value::TypedNull(k) => format!("Null({k:?})"),
        }
    }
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

macro_rules! impl_value_type {
    ($($ty:ty => $kind:ident),* $(,)?) => {$(
        impl ValueType for $ty {
            const NULL: Value = Value::TypedNull(NullKind::$kind);
        }
    )*};
}

impl_value_type! {
    bool => Bool, i16 => I16, i32 => I32, i64 => I64, u32 => I64, f32 => F32, f64 => F64,
    Decimal => Decimal, String => Text, &str => Text, &String => Text,
    Vec<u8> => Bytes, &[u8] => Bytes,
    NaiveDate => Date, NaiveTime => Time, NaiveDateTime => DateTime,
    DateTime<Utc> => DateTimeUtc, Uuid => Uuid,
}

/// A list has no single SQL type; `None` is the untyped NULL.
impl<T: Into<Value>> ValueType for Vec<T> {}

/// A collection bound as a single array parameter, for PostgreSQL's `= any(:ids)`.
///
/// ```ignore
/// db.query::<User>("select * from users where id = any(:ids)")
///     .param("ids", Array(ids)) // one placeholder, however many ids
///     .fetch_all().await?;
/// ```
///
/// A `Vec` (a [`Value::List`]) expands to a placeholder per element and is capped by
/// [`Dialect::max_parameters`](crate::Dialect::max_parameters); an array is not. An
/// empty array is valid (`= any('{}')` matches nothing). The server picks the array's
/// element type from the statement; the elements are converted to it. Only PostgreSQL
/// supports arrays.
#[derive(Debug, Clone, PartialEq)]
pub struct Array<T>(pub Vec<T>);

impl<T: Into<Value>> From<Array<T>> for Value {
    fn from(v: Array<T>) -> Self {
        Value::Array(v.0.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value>> ValueType for Array<T> {
    const NULL: Value = Value::TypedNull(NullKind::Array);
}

impl<T: ValueType> ValueType for Option<T> {
    const NULL: Value = T::NULL;
}

/// `None` becomes a NULL of `T`'s SQL type (see [`ValueType`]).
impl<T: ValueType> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(T::NULL, Into::into)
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
            Value::Null | Value::TypedNull(_) => Ok(None),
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
        assert_eq!(Value::from(None::<i32>), Value::TypedNull(NullKind::I32));
        assert_eq!(Value::from(Some(3_i32)), Value::I32(3));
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

    #[test]
    fn array_is_one_value_and_none_is_a_typed_null() {
        let v = Value::from(Array(vec![1_i64, 2]));
        assert_eq!(v, Value::Array(vec![Value::I64(1), Value::I64(2)]));
        assert_eq!(v.kind(), "Array(2 items)");
        assert_eq!(Value::from(Array::<i32>(vec![])), Value::Array(vec![]));
        assert_eq!(
            Value::from(None::<Array<i32>>),
            Value::TypedNull(NullKind::Array)
        );
        assert!(!v.is_null());
    }

    #[test]
    fn none_carries_the_sql_type() {
        use NullKind as K;
        let t = |v: Value, k| assert_eq!(v, Value::TypedNull(k));
        t(None::<bool>.into(), K::Bool);
        t(None::<i16>.into(), K::I16);
        t(None::<i32>.into(), K::I32);
        t(None::<i64>.into(), K::I64);
        t(None::<u32>.into(), K::I64);
        t(None::<f32>.into(), K::F32);
        t(None::<f64>.into(), K::F64);
        t(None::<Decimal>.into(), K::Decimal);
        t(None::<String>.into(), K::Text);
        t(None::<&str>.into(), K::Text);
        t(None::<&String>.into(), K::Text);
        t(None::<Vec<u8>>.into(), K::Bytes);
        t(None::<&[u8]>.into(), K::Bytes);
        t(None::<NaiveDate>.into(), K::Date);
        t(None::<NaiveTime>.into(), K::Time);
        t(None::<NaiveDateTime>.into(), K::DateTime);
        t(None::<DateTime<Utc>>.into(), K::DateTimeUtc);
        t(None::<Uuid>.into(), K::Uuid);
    }

    #[test]
    fn nested_options_and_lists() {
        assert_eq!(
            Value::from(None::<Option<i32>>),
            Value::TypedNull(NullKind::I32)
        );
        assert_eq!(
            Value::from(Some(None::<i32>)),
            Value::TypedNull(NullKind::I32)
        );
        assert_eq!(Value::from(Some(Some(4_i32))), Value::I32(4));
        // A list has no single SQL type.
        assert_eq!(Value::from(None::<Vec<i64>>), Value::Null);
        assert_eq!(
            Value::from(vec![None::<i32>, Some(1)]),
            Value::List(vec![Value::TypedNull(NullKind::I32), Value::I32(1)])
        );
    }

    #[test]
    fn typed_null_reads_as_none_and_is_null() {
        let v = Value::TypedNull(NullKind::Bytes);
        assert!(v.is_null() && Value::Null.is_null() && !Value::I32(0).is_null());
        assert_eq!(Option::<Vec<u8>>::try_from(v.clone()).unwrap(), None);
        assert!(Vec::<u8>::try_from(v.clone()).is_err());
        assert_eq!(v.kind(), "Null(Bytes)");
    }

    #[test]
    fn user_types_can_opt_into_untyped_null() {
        struct Id(i32);
        impl From<Id> for Value {
            fn from(v: Id) -> Self {
                Value::I32(v.0)
            }
        }
        impl ValueType for Id {}
        assert_eq!(Value::from(None::<Id>), Value::Null);
        assert_eq!(Value::from(Some(Id(2))), Value::I32(2));
    }
}
