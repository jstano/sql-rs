use sql_core::{Decimal, Error, NullKind, Result, Uuid, Value, chrono};
use tiberius::{ColumnData, ColumnType, FromSql, Query};

/// Binds `value` as the next `@Pn` parameter.
pub fn bind(query: &mut Query<'_>, value: &Value) -> Result<()> {
    match value {
        // An untyped NULL binds as nvarchar; SQL Server converts that to most column
        // types, but not to varbinary. Typed NULLs bind as their own type.
        Value::Null => query.bind(Option::<&str>::None),
        Value::TypedNull(kind) => match kind {
            NullKind::Bool => query.bind(Option::<bool>::None),
            NullKind::I16 => query.bind(Option::<i16>::None),
            NullKind::I32 => query.bind(Option::<i32>::None),
            NullKind::I64 => query.bind(Option::<i64>::None),
            NullKind::F32 => query.bind(Option::<f32>::None),
            NullKind::F64 => query.bind(Option::<f64>::None),
            NullKind::Decimal => query.bind(Option::<Decimal>::None),
            NullKind::Text => query.bind(Option::<&str>::None),
            NullKind::Bytes => query.bind(Option::<&[u8]>::None),
            NullKind::Date => query.bind(Option::<chrono::NaiveDate>::None),
            NullKind::Time => query.bind(Option::<chrono::NaiveTime>::None),
            NullKind::DateTime => query.bind(Option::<chrono::NaiveDateTime>::None),
            NullKind::DateTimeUtc => query.bind(Option::<chrono::DateTime<chrono::Utc>>::None),
            NullKind::DateTimeOffset => {
                query.bind(Option::<chrono::DateTime<chrono::FixedOffset>>::None)
            }
            NullKind::Uuid => query.bind(Option::<Uuid>::None),
            _ => query.bind(Option::<&str>::None),
        },
        Value::Bool(v) => query.bind(*v),
        Value::I16(v) => query.bind(*v),
        Value::I32(v) => query.bind(*v),
        Value::I64(v) => query.bind(*v),
        Value::F32(v) => query.bind(*v),
        Value::F64(v) => query.bind(*v),
        Value::Decimal(v) => query.bind(*v),
        Value::Text(v) => query.bind(v.clone()),
        Value::Bytes(v) => query.bind(v.clone()),
        Value::Date(v) => query.bind(*v),
        Value::Time(v) => query.bind(*v),
        Value::DateTime(v) => query.bind(*v),
        Value::DateTimeUtc(v) => query.bind(*v),
        Value::DateTimeOffset(v) => query.bind(*v),
        Value::Uuid(v) => query.bind(*v),
        Value::Inet(v) => query.bind(v.to_string()),
        Value::Interval(_) => {
            return Err(Error::UnsupportedType(
                "interval parameters are only supported on PostgreSQL".into(),
            ));
        }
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
    }
    Ok(())
}

pub fn read_row(row: tiberius::Row) -> Result<Vec<Value>> {
    let money: Vec<bool> = row
        .columns()
        .iter()
        .map(|c| matches!(c.column_type(), ColumnType::Money | ColumnType::Money4))
        .collect();
    row.into_iter()
        .enumerate()
        .map(|(i, data)| match (&data, money.get(i)) {
            (ColumnData::F64(v), Some(true)) => Ok(v.map_or(Value::Null, money_value)),
            _ => read_value(data),
        })
        .collect()
}

/// Converts a `money` / `smallmoney` value that tiberius has already decoded to `f64`
/// into an exact-scale `Decimal` (4 decimals).
///
/// tiberius 0.13 exposes no raw bytes for money: it computes `scaled_i64 as f64 / 1e4`
/// while decoding. Rounding `f * 1e4` back to an integer recovers the stored value
/// exactly whenever the scaled integer is below 2^51 (about 225 billion units, which
/// covers `smallmoney` entirely). Above that the `f64` has already lost low digits in
/// the driver, so the result is the nearest `f64`-representable amount (off by at most
/// about 0.1 at the `money` extremes of +-922 trillion).
fn money_value(f: f64) -> Value {
    let scaled = (f * 1e4).round();
    // Finite and within i64 range (money cannot exceed it); saturate defensively.
    Value::Decimal(Decimal::from_i128_with_scale(scaled as i128, 4))
}

fn read_value(data: ColumnData<'static>) -> Result<Value> {
    macro_rules! opt {
        ($v:expr, $wrap:expr) => {
            $v.map_or(Value::Null, $wrap)
        };
    }
    fn conv<'a, T: FromSql<'a>>(data: &'a ColumnData<'static>) -> Result<Option<T>> {
        T::from_sql(data).map_err(Error::driver)
    }

    Ok(match &data {
        ColumnData::Bit(v) => opt!(*v, Value::Bool),
        // tinyint is unsigned 0-255; i16 holds it losslessly.
        ColumnData::U8(v) => opt!(*v, |v| Value::I16(v.into())),
        ColumnData::I16(v) => opt!(*v, Value::I16),
        ColumnData::I32(v) => opt!(*v, Value::I32),
        ColumnData::I64(v) => opt!(*v, Value::I64),
        ColumnData::F32(v) => opt!(*v, Value::F32),
        ColumnData::F64(v) => opt!(*v, Value::F64),
        ColumnData::Numeric(_) => opt!(conv::<Decimal>(&data)?, Value::Decimal),
        ColumnData::String(v) => opt!(v.as_ref(), |s| Value::Text(s.to_string())),
        ColumnData::Binary(v) => opt!(v.as_ref(), |b| Value::Bytes(b.to_vec())),
        ColumnData::Guid(v) => opt!(*v, |g: Uuid| Value::Uuid(g)),
        ColumnData::Date(_) => opt!(conv::<chrono::NaiveDate>(&data)?, Value::Date),
        ColumnData::Time(_) => opt!(conv::<chrono::NaiveTime>(&data)?, Value::Time),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            opt!(conv::<chrono::NaiveDateTime>(&data)?, Value::DateTime)
        }
        ColumnData::DateTimeOffset(_) => {
            opt!(
                conv::<chrono::DateTime<chrono::FixedOffset>>(&data)?,
                Value::DateTimeOffset
            )
        }
        ColumnData::Xml(v) => opt!(v.as_ref(), |x| Value::Text(x.to_string())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Value {
        Value::Decimal(s.parse().unwrap())
    }

    #[test]
    fn money_is_exact_in_the_safe_range() {
        for (scaled, text) in [
            (1i64, "0.0001"),
            (11000, "1.1"),
            (-11000, "-1.1"),
            (0, "0.0000"),
            (2_147_483_647, "214748.3647"),
            (-2_147_483_648, "-214748.3648"),
            (2_250_000_000_000_000, "225000000000.0000"),
        ] {
            // What tiberius hands over: scaled / 1e4 as f64.
            let f = scaled as f64 / 1e4;
            assert_eq!(money_value(f), dec(text), "{text}");
        }
    }

    #[test]
    fn money_extremes_are_close() {
        let Value::Decimal(d) = money_value(i64::MAX as f64 / 1e4) else {
            panic!("not a decimal")
        };
        let diff = (d - "922337203685477.5807".parse::<Decimal>().unwrap()).abs();
        assert!(diff < Decimal::ONE, "{d}");
    }

    #[test]
    fn money_reads_as_f64_again() {
        assert_eq!(f64::try_from(money_value(1.1)).unwrap(), 1.1);
    }

    #[test]
    fn xml_reads_as_text() {
        let xml = tiberius::xml::XmlData::new("<a>é</a>");
        let v = read_value(ColumnData::Xml(Some(std::borrow::Cow::Owned(xml)))).unwrap();
        assert_eq!(v, Value::Text("<a>é</a>".into()));
        assert_eq!(read_value(ColumnData::Xml(None)).unwrap(), Value::Null);
    }
}
