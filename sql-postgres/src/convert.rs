use bytes_compat::BytesMut;
#[cfg(test)]
use sql_core::NullKind;
use sql_core::{Decimal, Error, Result, Uuid, Value};
use std::error::Error as StdError;
use tokio_postgres::types::{FromSql, IsNull, Kind, ToSql, Type, to_sql_checked};

mod bytes_compat {
    pub use tokio_postgres::types::private::BytesMut;
}

type BoxError = Box<dyn StdError + Sync + Send>;

/// Adapts a [`Value`] to whatever type the server inferred for the parameter, so
/// an `i32` can bind to a `bigint` column, a `String` to a `uuid`, and so on.
///
/// Parameters are sent in binary format, so every arm must either convert to `ty` or
/// fail: bytes written for one type are otherwise silently read as another.
#[derive(Debug)]
pub struct PgParam<'a>(pub &'a Value);

fn int_param(n: i64, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, BoxError> {
    match *ty {
        Type::INT2 => i16::try_from(n)?.to_sql(ty, out),
        Type::INT4 => i32::try_from(n)?.to_sql(ty, out),
        Type::INT8 => n.to_sql(ty, out),
        Type::OID => u32::try_from(n)?.to_sql(ty, out),
        Type::FLOAT4 => (n as f32).to_sql(ty, out),
        Type::FLOAT8 => (n as f64).to_sql(ty, out),
        Type::NUMERIC => Decimal::from(n).to_sql(ty, out),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::UNKNOWN => n.to_string().to_sql(ty, out),
        _ => Err(format!("cannot bind integer to {ty}").into()),
    }
}

fn text_param(v: &String, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, BoxError> {
    match *ty {
        Type::UUID => Uuid::parse_str(v)?.to_sql(ty, out),
        // The binary format of these is the text itself.
        Type::JSON | Type::XML => v.to_sql(ty, out),
        // jsonb is a version byte (1) followed by the text.
        Type::JSONB => {
            out.extend_from_slice(&[1]);
            out.extend_from_slice(v.as_bytes());
            Ok(IsNull::No)
        }
        _ if matches!(ty.kind(), Kind::Enum(_)) => v.to_sql(ty, out),
        _ => v.to_sql_checked(ty, out),
    }
}

impl ToSql for PgParam<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, BoxError> {
        // A domain is sent in the format of the type underneath it.
        let mut ty = ty;
        while let Kind::Domain(base) = ty.kind() {
            ty = base;
        }
        match self.0 {
            Value::Null | Value::TypedNull(_) => Ok(IsNull::Yes),
            Value::Bool(v) => v.to_sql_checked(ty, out),
            Value::I16(v) => int_param((*v).into(), ty, out),
            Value::I32(v) => int_param((*v).into(), ty, out),
            Value::I64(v) => int_param(*v, ty, out),
            Value::F32(v) => match *ty {
                Type::FLOAT8 => f64::from(*v).to_sql(ty, out),
                Type::NUMERIC => Decimal::try_from(*v)?.to_sql(ty, out),
                _ => v.to_sql_checked(ty, out),
            },
            Value::F64(v) => match *ty {
                Type::FLOAT4 => (*v as f32).to_sql(ty, out),
                Type::NUMERIC => Decimal::try_from(*v)?.to_sql(ty, out),
                _ => v.to_sql_checked(ty, out),
            },
            Value::Decimal(v) => match *ty {
                Type::FLOAT4 => f32::try_from(*v)?.to_sql(ty, out),
                Type::FLOAT8 => f64::try_from(*v)?.to_sql(ty, out),
                _ => v.to_sql_checked(ty, out),
            },
            Value::Text(v) => text_param(v, ty, out),
            Value::Bytes(v) => v.to_sql_checked(ty, out),
            Value::Date(v) => v.to_sql_checked(ty, out),
            Value::Time(v) => v.to_sql_checked(ty, out),
            Value::DateTime(v) => match *ty {
                Type::TIMESTAMPTZ => v.and_utc().to_sql(ty, out),
                _ => v.to_sql_checked(ty, out),
            },
            Value::DateTimeUtc(v) => match *ty {
                Type::TIMESTAMP => v.naive_utc().to_sql(ty, out),
                _ => v.to_sql_checked(ty, out),
            },
            Value::Uuid(v) => v.to_sql_checked(ty, out),
            Value::List(_) => Err("list parameters must be expanded before binding".into()),
            // Each element is adapted to the element type the server inferred, so an
            // `Array<i32>` binds to `bigint[]`; the slice impl rejects a non-array type.
            Value::Array(items) => {
                let items: Vec<PgParam<'_>> = items.iter().map(PgParam).collect();
                items.as_slice().to_sql_checked(ty, out)
            }
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    to_sql_checked!();
}

/// The raw bytes of a column of any type, so a domain can be decoded as the type
/// underneath it: the `FromSql` impls of `String` and friends reject a domain.
struct Raw<'a>(Option<&'a [u8]>);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> std::result::Result<Self, BoxError> {
        Ok(Raw(Some(raw)))
    }

    fn from_sql_null(_: &Type) -> std::result::Result<Self, BoxError> {
        Ok(Raw(None))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// Decodes the text of a json (the text itself) or jsonb (a version byte, then the
/// text) value.
fn json_text(ty: &Type, raw: &[u8]) -> std::result::Result<String, BoxError> {
    let text = if *ty == Type::JSONB {
        match raw.split_first() {
            Some((1, text)) => text,
            _ => return Err("unsupported jsonb version".into()),
        }
    } else {
        raw
    };
    Ok(std::str::from_utf8(text)?.to_owned())
}

pub fn read_value(row: &tokio_postgres::Row, i: usize) -> Result<Value> {
    let column = &row.columns()[i];
    let raw = row.try_get::<_, Raw>(i).map_err(Error::driver)?.0;
    decode(column.type_(), raw).map_err(|e| match e {
        Decoded::Unsupported => {
            Error::UnsupportedType(format!("{} (column {})", column.type_(), column.name()))
        }
        Decoded::Failed(e) => Error::driver(DecodeError(e.to_string())),
    })
}

#[derive(Debug)]
struct DecodeError(String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for DecodeError {}

enum Decoded {
    Unsupported,
    Failed(BoxError),
}

impl From<BoxError> for Decoded {
    fn from(e: BoxError) -> Self {
        Decoded::Failed(e)
    }
}

/// Converts the binary value of a column of type `ty` into a [`Value`].
fn decode(ty: &Type, raw: Option<&[u8]>) -> std::result::Result<Value, Decoded> {
    // A domain is stored in the format of the type underneath it.
    let mut ty = ty;
    while let Kind::Domain(base) = ty.kind() {
        ty = base;
    }
    macro_rules! get {
        ($t:ty, $wrap:expr) => {
            <Option<$t> as FromSql>::from_sql_nullable(ty, raw)?.map_or(Value::Null, $wrap)
        };
    }

    Ok(match *ty {
        Type::BOOL => get!(bool, Value::Bool),
        Type::INT2 => get!(i16, Value::I16),
        Type::INT4 => get!(i32, Value::I32),
        Type::INT8 => get!(i64, Value::I64),
        Type::OID => get!(u32, |v| Value::I64(v.into())),
        Type::FLOAT4 => get!(f32, Value::F32),
        Type::FLOAT8 => get!(f64, Value::F64),
        Type::NUMERIC => get!(Decimal, Value::Decimal),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            get!(String, Value::Text)
        }
        Type::JSON | Type::JSONB => match raw {
            Some(raw) => Value::Text(json_text(ty, raw)?),
            None => Value::Null,
        },
        Type::BYTEA => get!(Vec<u8>, Value::Bytes),
        Type::DATE => get!(chrono::NaiveDate, Value::Date),
        Type::TIME => get!(chrono::NaiveTime, Value::Time),
        Type::TIMESTAMP => get!(chrono::NaiveDateTime, Value::DateTime),
        Type::TIMESTAMPTZ => get!(chrono::DateTime<chrono::Utc>, Value::DateTimeUtc),
        Type::UUID => get!(Uuid, Value::Uuid),
        // The binary format of an enum is its label.
        _ if matches!(ty.kind(), Kind::Enum(_)) => match raw {
            Some(raw) => Value::Text(
                std::str::from_utf8(raw)
                    .map_err(|e| Decoded::Failed(e.into()))?
                    .to_owned(),
            ),
            None => Value::Null,
        },
        _ => return Err(Decoded::Unsupported),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sql_core::chrono::{NaiveDate, NaiveTime};

    fn bind(value: Value, ty: Type) -> std::result::Result<Vec<u8>, BoxError> {
        let mut out = BytesMut::new();
        PgParam(&value).to_sql(&ty, &mut out)?;
        Ok(out.to_vec())
    }

    #[test]
    fn mismatched_types_are_rejected() {
        let date = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let time = NaiveTime::from_hms_opt(1, 2, 3).unwrap();
        for (value, ty) in [
            (Value::Text("1234".into()), Type::INT4),
            (Value::Text("2026-01-02".into()), Type::DATE),
            (Value::Bool(true), Type::TEXT),
            (Value::Bool(true), Type::INT4),
            (Value::F32(1.5), Type::INT4),
            (Value::F64(1.5), Type::INT8),
            (Value::Decimal(Decimal::ONE), Type::INT4),
            (Value::Bytes(vec![0, 0, 0, 1]), Type::INT4),
            (Value::Date(date), Type::INT4),
            (Value::Time(time), Type::INT8),
            (Value::DateTime(date.and_time(time)), Type::DATE),
            (
                Value::DateTimeUtc(date.and_time(time).and_utc()),
                Type::INT8,
            ),
            (Value::Uuid(Uuid::nil()), Type::TEXT),
            (Value::I32(1), Type::BOOL),
        ] {
            assert!(
                bind(value.clone(), ty.clone()).is_err(),
                "{value:?} as {ty}"
            );
        }
    }

    #[test]
    fn supported_conversions_write_the_target_format() {
        assert_eq!(
            bind(Value::I32(1), Type::INT8).unwrap(),
            1_i64.to_be_bytes()
        );
        assert_eq!(
            bind(Value::F32(1.5), Type::FLOAT8).unwrap(),
            1.5_f64.to_be_bytes()
        );
        assert_eq!(
            bind(Value::Decimal(Decimal::ONE), Type::FLOAT4).unwrap(),
            1_f32.to_be_bytes()
        );
        let id = Uuid::nil().to_string();
        assert_eq!(bind(Value::Text(id), Type::UUID).unwrap(), [0; 16]);
        assert_eq!(bind(Value::Text("{}".into()), Type::JSON).unwrap(), b"{}");

        let mood = Type::new("mood".into(), 90000, Kind::Enum(vec![]), "public".into());
        assert_eq!(bind(Value::Text("ok".into()), mood).unwrap(), b"ok");
        let key = Type::new(
            "key".into(),
            90001,
            Kind::Domain(Type::INT4),
            "public".into(),
        );
        assert_eq!(bind(Value::I64(7), key).unwrap(), 7_i32.to_be_bytes());
    }

    fn domain(base: Type) -> Type {
        Type::new("dom".into(), 90002, Kind::Domain(base), "public".into())
    }

    #[test]
    fn arrays_adapt_to_the_inferred_element_type() {
        let ints = |v: &[i32]| Value::Array(v.iter().map(|n| Value::I32(*n)).collect());
        // An i32 array binds to bigint[], smallint[] and text[] like the scalar does.
        assert_eq!(
            bind(ints(&[1, 2]), Type::INT8_ARRAY).unwrap(),
            vec![1_i64, 2].to_sql_vec(&Type::INT8_ARRAY)
        );
        assert_eq!(
            bind(ints(&[1, 2]), Type::INT2_ARRAY).unwrap(),
            vec![1_i16, 2].to_sql_vec(&Type::INT2_ARRAY)
        );
        assert_eq!(
            bind(ints(&[1, 2]), Type::TEXT_ARRAY).unwrap(),
            vec!["1".to_string(), "2".to_string()].to_sql_vec(&Type::TEXT_ARRAY)
        );
        // NULL elements and an empty array are fine.
        assert_eq!(
            bind(
                Value::Array(vec![Value::I32(1), Value::TypedNull(NullKind::I32)]),
                Type::INT4_ARRAY
            )
            .unwrap(),
            vec![Some(1_i32), None].to_sql_vec(&Type::INT4_ARRAY)
        );
        assert_eq!(
            bind(ints(&[]), Type::INT4_ARRAY).unwrap(),
            Vec::<i32>::new().to_sql_vec(&Type::INT4_ARRAY)
        );
        let id = Value::Text(Uuid::nil().to_string());
        assert_eq!(
            bind(Value::Array(vec![id]), Type::UUID_ARRAY).unwrap(),
            vec![Uuid::nil()].to_sql_vec(&Type::UUID_ARRAY)
        );
        // Not an array type, wrong element type, or out of range: all errors.
        assert!(bind(ints(&[1]), Type::INT4).is_err());
        assert!(bind(ints(&[1]), Type::BOOL_ARRAY).is_err());
        assert!(bind(ints(&[70_000]), Type::INT2_ARRAY).is_err());
        assert!(bind(Value::Array(vec![ints(&[1])]), Type::INT4_ARRAY).is_err());
    }

    trait ToSqlVec {
        fn to_sql_vec(&self, ty: &Type) -> Vec<u8>;
    }

    impl<T: ToSql> ToSqlVec for Vec<T> {
        fn to_sql_vec(&self, ty: &Type) -> Vec<u8> {
            let mut out = BytesMut::new();
            self.to_sql(ty, &mut out).unwrap();
            out.to_vec()
        }
    }

    #[test]
    fn jsonb_is_written_with_a_version_byte() {
        assert_eq!(
            bind(Value::Text("{}".into()), Type::JSONB).unwrap(),
            b"\x01{}"
        );
        assert_eq!(
            bind(Value::Text("{}".into()), domain(Type::JSONB)).unwrap(),
            b"\x01{}"
        );
    }

    #[test]
    fn domains_enums_and_json_are_read_as_their_base() {
        let text = |v: Option<&[u8]>, ty: &Type| match decode(ty, v) {
            Ok(v) => v,
            Err(_) => panic!("decode failed for {ty}"),
        };
        assert_eq!(
            text(Some(b"hi"), &domain(Type::TEXT)),
            Value::Text("hi".into())
        );
        assert_eq!(
            text(Some(&7_i32.to_be_bytes()), &domain(domain(Type::INT4))),
            Value::I32(7)
        );
        assert_eq!(text(None, &domain(Type::TEXT)), Value::Null);
        let mood = Type::new("mood".into(), 90000, Kind::Enum(vec![]), "public".into());
        assert_eq!(text(Some(b"ok"), &mood), Value::Text("ok".into()));
        assert_eq!(text(Some(b"{}"), &Type::JSON), Value::Text("{}".into()));
        assert_eq!(
            text(Some(b"\x01{\"a\":1}"), &Type::JSONB),
            Value::Text("{\"a\":1}".into())
        );
        assert_eq!(
            text(Some(b"\x01[]"), &domain(Type::JSONB)),
            Value::Text("[]".into())
        );
        assert!(decode(&Type::JSONB, Some(b"\x02{}")).is_err());
        assert!(matches!(
            decode(&Type::INT4_ARRAY, Some(b"")),
            Err(Decoded::Unsupported)
        ));
    }
}
