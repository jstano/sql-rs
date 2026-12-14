use sql_core::{Decimal, Error, NullKind, Result, Uuid, Value, chrono};
use tiberius::{ColumnData, FromSql, Query};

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
        Value::Uuid(v) => query.bind(*v),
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
    row.into_iter().map(read_value).collect()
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
                conv::<chrono::DateTime<chrono::Utc>>(&data)?,
                Value::DateTimeUtc
            )
        }
        ColumnData::Xml(_) => return Err(Error::UnsupportedType("xml".into())),
    })
}
