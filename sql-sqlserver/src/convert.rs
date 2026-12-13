use sql_core::{Decimal, Error, Result, Uuid, Value, chrono};
use tiberius::{ColumnData, FromSql, Query};

/// Binds `value` as the next `@Pn` parameter.
pub fn bind(query: &mut Query<'_>, value: &Value) -> Result<()> {
    match value {
        // NULLs are untyped here; SQL Server coerces them to the target column type.
        Value::Null => query.bind(Option::<&str>::None),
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
