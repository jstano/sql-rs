use rusqlite::types::{Value as SqliteValue, ValueRef};
use rust_decimal::prelude::ToPrimitive;
use sql_core::{Decimal, Error, Result, Value};

/// SQLite has no date, time, UUID or decimal types. Dates, times and UUIDs are stored
/// as text in the form SQLite's own date functions use (UTC for zoned timestamps).
pub fn bind(value: Value) -> Result<SqliteValue> {
    Ok(match value {
        Value::Null | Value::TypedNull(_) => SqliteValue::Null,
        Value::Bool(v) => SqliteValue::Integer(v.into()),
        Value::I16(v) => SqliteValue::Integer(v.into()),
        Value::I32(v) => SqliteValue::Integer(v.into()),
        Value::I64(v) => SqliteValue::Integer(v),
        Value::F32(v) => SqliteValue::Real(v.into()),
        Value::F64(v) => SqliteValue::Real(v),
        Value::Decimal(v) => decimal(v),
        Value::Text(v) => SqliteValue::Text(v),
        Value::Bytes(v) => SqliteValue::Blob(v),
        Value::Date(v) => SqliteValue::Text(v.format("%F").to_string()),
        Value::Time(v) => SqliteValue::Text(v.format("%T%.f").to_string()),
        Value::DateTime(v) => SqliteValue::Text(v.format("%F %T%.f").to_string()),
        Value::DateTimeUtc(v) => SqliteValue::Text(v.naive_utc().format("%F %T%.f").to_string()),
        Value::Uuid(v) => SqliteValue::Text(v.to_string()),
        Value::Array(_) => {
            return Err(Error::UnsupportedType(
                "array parameters are only supported on PostgreSQL; use a list in `in (:name)`"
                    .into(),
            ));
        }
        Value::List(_) => {
            return Err(Error::UnsupportedType(
                "list parameters must be expanded before binding".into(),
            ));
        }
    })
}

/// Binds a number where that is exact, because SQLite orders every number before every
/// text, which would make `sum(amount) > :min` silently wrong. A decimal with more
/// digits than a double can hold is bound as text instead.
fn decimal(value: Decimal) -> SqliteValue {
    if value.fract().is_zero()
        && let Some(n) = value.to_i64()
    {
        return SqliteValue::Integer(n);
    }
    match value.to_f64() {
        Some(f) if f.to_string().parse() == Ok(value) => SqliteValue::Real(f),
        _ => SqliteValue::Text(value.to_string()),
    }
}

pub fn read(value: ValueRef<'_>) -> Result<Value> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(v) => Value::I64(v),
        ValueRef::Real(v) => Value::F64(v),
        ValueRef::Text(v) => Value::Text(std::str::from_utf8(v).map_err(Error::driver)?.into()),
        ValueRef::Blob(v) => Value::Bytes(v.into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_bind_as_numbers_only_when_exact() {
        let bound = |s: &str| decimal(s.parse().unwrap());
        assert_eq!(bound("10.00"), SqliteValue::Integer(10));
        assert_eq!(bound("12.50"), SqliteValue::Real(12.5));
        assert_eq!(
            bound("0.1234567890123456789012345"),
            SqliteValue::Text("0.1234567890123456789012345".into())
        );
    }
}
