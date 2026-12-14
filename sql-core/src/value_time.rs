//! Conversions between the `time` crate's types and the chrono-based [`Value`] variants
//! (feature `time`). No variants of their own: a `time::Date` is a [`Value::Date`], and so
//! on, so every backend handles them already.
//!
//! Reading is exact (nanoseconds included) and fails when the value does not fit the
//! `time` type: a `time` type is narrower than chrono's (years are limited to +-9999
//! unless the `large-dates` feature is on) and has no leap second. Binding is exact too;
//! the one value that cannot be represented, a `large-dates` year outside chrono's
//! +-262,142 range, binds as its text form, which the database then rejects.

use crate::{Error, Result, Value, ValueType};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use chrono::{LocalResult, TimeZone};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

fn to_naive_date(d: Date) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(d.year(), u8::from(d.month()).into(), d.day().into())
}

fn to_naive_time(t: Time) -> Option<NaiveTime> {
    NaiveTime::from_hms_nano_opt(
        t.hour().into(),
        t.minute().into(),
        t.second().into(),
        t.nanosecond(),
    )
}

fn to_naive_date_time(t: PrimitiveDateTime) -> Option<NaiveDateTime> {
    Some(to_naive_date(t.date())?.and_time(to_naive_time(t.time())?))
}

fn to_offset_date_time(t: OffsetDateTime) -> Option<DateTime<FixedOffset>> {
    let offset = FixedOffset::east_opt(t.offset().whole_seconds())?;
    let local = to_naive_date_time(PrimitiveDateTime::new(t.date(), t.time()))?;
    match offset.from_local_datetime(&local) {
        LocalResult::Single(t) => Some(t),
        _ => None,
    }
}

fn from_naive_date(d: NaiveDate) -> Option<Date> {
    let month = Month::try_from(u8::try_from(d.month()).ok()?).ok()?;
    Date::from_calendar_date(d.year(), month, u8::try_from(d.day()).ok()?).ok()
}

fn from_naive_time(t: NaiveTime) -> Option<Time> {
    // chrono stores a leap second as a nanosecond of 1_000_000_000 or more; `time` has none.
    Time::from_hms_nano(
        u8::try_from(t.hour()).ok()?,
        u8::try_from(t.minute()).ok()?,
        u8::try_from(t.second()).ok()?,
        t.nanosecond(),
    )
    .ok()
}

fn from_naive_date_time(t: NaiveDateTime) -> Option<PrimitiveDateTime> {
    Some(PrimitiveDateTime::new(
        from_naive_date(t.date())?,
        from_naive_time(t.time())?,
    ))
}

fn from_offset_date_time(t: DateTime<FixedOffset>) -> Option<OffsetDateTime> {
    let offset = UtcOffset::from_whole_seconds(t.offset().local_minus_utc()).ok()?;
    Some(from_naive_date_time(t.naive_local())?.assume_offset(offset))
}

macro_rules! time_type {
    ($ty:ty, $variant:ident, $to:expr, $from:expr, $name:literal) => {
        impl From<$ty> for Value {
            fn from(v: $ty) -> Self {
                match $to(v) {
                    Some(v) => Value::$variant(v),
                    None => Value::Text(v.to_string()),
                }
            }
        }

        impl ValueType for $ty {
            const NULL: Value = Value::TypedNull(crate::NullKind::$variant);
        }

        impl TryFrom<Value> for $ty {
            type Error = Error;

            fn try_from(value: Value) -> Result<Self> {
                match value.clone().try_into().ok().and_then($from) {
                    Some(v) => Ok(v),
                    None => Err(Error::conversion(&value, $name)),
                }
            }
        }
    };
}

time_type!(Date, Date, to_naive_date, from_naive_date, "time::Date");
time_type!(Time, Time, to_naive_time, from_naive_time, "time::Time");
time_type!(
    PrimitiveDateTime,
    DateTime,
    to_naive_date_time,
    from_naive_date_time,
    "time::PrimitiveDateTime"
);
time_type!(
    OffsetDateTime,
    DateTimeOffset,
    to_offset_date_time,
    from_offset_date_time,
    "time::OffsetDateTime"
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NullKind;
    use time::macros::{date, datetime, time};

    #[test]
    fn round_trips_exactly() {
        let d = date!(2026 - 01 - 02);
        assert_eq!(
            Value::from(d),
            Value::Date(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap())
        );
        assert_eq!(Date::try_from(Value::from(d)).unwrap(), d);

        let t = time!(03:04:05.123_456_789);
        assert_eq!(
            Value::from(t),
            Value::Time(NaiveTime::from_hms_nano_opt(3, 4, 5, 123_456_789).unwrap())
        );
        assert_eq!(Time::try_from(Value::from(t)).unwrap(), t);

        let p = datetime!(2026-01-02 03:04:05.123_456_789);
        assert_eq!(PrimitiveDateTime::try_from(Value::from(p)).unwrap(), p);

        let o = datetime!(2026-01-02 03:04:05.123_456_789 +05:30);
        let v = Value::from(o);
        let Value::DateTimeOffset(c) = &v else {
            panic!("{v:?}")
        };
        assert_eq!(c.offset().local_minus_utc(), 19_800);
        assert_eq!(c.timestamp_subsec_nanos(), 123_456_789);
        assert_eq!(OffsetDateTime::try_from(v).unwrap(), o);
        // A UTC value (PostgreSQL timestamptz) reads as offset zero.
        let utc =
            Value::DateTimeUtc(DateTime::from_timestamp(o.unix_timestamp(), 123_456_789).unwrap());
        assert_eq!(OffsetDateTime::try_from(utc).unwrap(), o);
    }

    #[test]
    fn out_of_range_and_wrong_values_are_errors() {
        // Beyond `time`'s default +-9999 years, and a leap second.
        let far = NaiveDate::from_ymd_opt(20_000, 1, 1).unwrap();
        assert!(Date::try_from(Value::Date(far)).is_err());
        let leap = NaiveTime::from_hms_nano_opt(23, 59, 59, 1_500_000_000).unwrap();
        assert!(Time::try_from(Value::Time(leap)).is_err());
        assert!(Date::try_from(Value::I32(1)).is_err());
        assert!(OffsetDateTime::try_from(Value::Text("soon".into())).is_err());
        // Text is parsed like the chrono types.
        assert_eq!(
            Date::try_from(Value::Text("2026-01-02".into())).unwrap(),
            date!(2026 - 01 - 02)
        );
    }

    #[test]
    fn none_is_a_typed_null() {
        assert_eq!(Value::from(None::<Date>), Value::TypedNull(NullKind::Date));
        assert_eq!(Value::from(None::<Time>), Value::TypedNull(NullKind::Time));
        assert_eq!(
            Value::from(None::<PrimitiveDateTime>),
            Value::TypedNull(NullKind::DateTime)
        );
        assert_eq!(
            Value::from(None::<OffsetDateTime>),
            Value::TypedNull(NullKind::DateTimeOffset)
        );
    }
}
