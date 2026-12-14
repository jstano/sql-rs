//! Value types with no `std` or chrono equivalent: PostgreSQL's `interval` and the
//! `inet` / `cidr` network types.

use crate::{Error, Result, Value};
use chrono::Duration;
use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// A PostgreSQL `interval`: calendar months, calendar days and microseconds, kept apart
/// because a month or a day is not a fixed length of time (`'1 month'` is 28 to 31 days,
/// `'1 day'` is 23 to 25 hours across a daylight-saving change).
///
/// Binds to `interval` columns and reads back from them; SQL Server and SQLite have no
/// such type and return [`Error::UnsupportedType`] on binding.
///
/// ```
/// use sql_core::Interval;
/// let i = Interval { months: 14, days: -3, microseconds: 1_500_000 };
/// assert_eq!(i, Interval::new(14, -3, 1_500_000));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Interval {
    pub months: i32,
    pub days: i32,
    pub microseconds: i64,
}

impl Interval {
    pub const fn new(months: i32, days: i32, microseconds: i64) -> Self {
        Interval {
            months,
            days,
            microseconds,
        }
    }

    /// The 16 bytes PostgreSQL sends: microseconds (i64), days (i32), months (i32), all
    /// big-endian.
    pub fn to_be_bytes(self) -> [u8; 16] {
        let mut out = [0; 16];
        out[..8].copy_from_slice(&self.microseconds.to_be_bytes());
        out[8..12].copy_from_slice(&self.days.to_be_bytes());
        out[12..].copy_from_slice(&self.months.to_be_bytes());
        out
    }

    /// The inverse of [`to_be_bytes`](Self::to_be_bytes); `None` unless `raw` is 16 bytes.
    pub fn from_be_bytes(raw: &[u8]) -> Option<Self> {
        let raw: &[u8; 16] = raw.try_into().ok()?;
        Some(Interval {
            microseconds: i64::from_be_bytes(raw[..8].try_into().ok()?),
            days: i32::from_be_bytes(raw[8..12].try_into().ok()?),
            months: i32::from_be_bytes(raw[12..].try_into().ok()?),
        })
    }
}

/// Fails unless `months` is 0: a month has no fixed length. Days count as 24 hours.
impl TryFrom<Interval> for Duration {
    type Error = Error;

    fn try_from(v: Interval) -> Result<Self> {
        let out_of_range = || Error::conversion(&Value::Interval(v), "Duration");
        if v.months != 0 {
            return Err(out_of_range());
        }
        Duration::try_days(v.days.into())
            .and_then(|d| d.checked_add(&Duration::microseconds(v.microseconds)))
            .ok_or_else(out_of_range)
    }
}

/// A `Duration` is a fixed length of time, so it becomes microseconds only (no days or
/// months). Fails when it does not fit in an `i64` of microseconds (about 292,000 years).
impl TryFrom<Duration> for Interval {
    type Error = Error;

    fn try_from(v: Duration) -> Result<Self> {
        match v.num_microseconds() {
            Some(microseconds) => Ok(Interval::new(0, 0, microseconds)),
            None => Err(Error::UnsupportedType(
                "duration does not fit in an interval".into(),
            )),
        }
    }
}

/// An IP address with a prefix length: PostgreSQL's `inet` (a host address, optionally
/// with a netmask) and `cidr` (a network, whose host bits are zero).
///
/// A plain [`IpAddr`] converts to the full-length prefix (`/32` or `/128`), and
/// [`IpAddr::try_from`] gives the address back when the prefix is full length. Text
/// forms are `10.0.0.1`, `10.0.0.0/8` and `::1/128`; `Display` leaves out a full-length
/// prefix, like PostgreSQL's `inet` output.
///
/// SQL Server and SQLite have no such type; it binds as text there and parses back from
/// text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IpNetwork {
    addr: IpAddr,
    prefix: u8,
}

impl IpNetwork {
    /// `None` when `prefix` is more than 32 (IPv4) or 128 (IPv6).
    pub fn new(addr: IpAddr, prefix: u8) -> Option<Self> {
        (prefix <= Self::max_prefix(&addr)).then_some(IpNetwork { addr, prefix })
    }

    fn max_prefix(addr: &IpAddr) -> u8 {
        match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        }
    }

    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// True when the prefix covers the whole address (`/32` or `/128`).
    pub fn is_host(&self) -> bool {
        self.prefix == Self::max_prefix(&self.addr)
    }

    /// The binary form PostgreSQL uses for both `inet` and `cidr`: address family
    /// (2 = IPv4, 3 = IPv6), prefix length, a `cidr` flag, the address length and the
    /// address bytes.
    pub fn to_pg_bytes(&self, cidr: bool) -> Vec<u8> {
        let (family, octets): (u8, Vec<u8>) = match self.addr {
            IpAddr::V4(a) => (2, a.octets().to_vec()),
            IpAddr::V6(a) => (3, a.octets().to_vec()),
        };
        let mut out = vec![family, self.prefix, cidr.into(), octets.len() as u8];
        out.extend(octets);
        out
    }

    /// The inverse of [`to_pg_bytes`](Self::to_pg_bytes); `None` for malformed input.
    pub fn from_pg_bytes(raw: &[u8]) -> Option<Self> {
        let [family, prefix, _is_cidr, len, octets @ ..] = raw else {
            return None;
        };
        if octets.len() != usize::from(*len) {
            return None;
        }
        let addr = match family {
            2 => IpAddr::from(<[u8; 4]>::try_from(octets).ok()?),
            3 => IpAddr::from(<[u8; 16]>::try_from(octets).ok()?),
            _ => return None,
        };
        IpNetwork::new(addr, *prefix)
    }
}

impl From<IpAddr> for IpNetwork {
    fn from(addr: IpAddr) -> Self {
        IpNetwork {
            addr,
            prefix: Self::max_prefix(&addr),
        }
    }
}

/// Fails when the prefix is not the full length of the address.
impl TryFrom<IpNetwork> for IpAddr {
    type Error = Error;

    fn try_from(v: IpNetwork) -> Result<Self> {
        if v.is_host() {
            Ok(v.addr)
        } else {
            Err(Error::conversion(&Value::Inet(v), "IpAddr"))
        }
    }
}

impl fmt::Display for IpNetwork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_host() {
            write!(f, "{}", self.addr)
        } else {
            write!(f, "{}/{}", self.addr, self.prefix)
        }
    }
}

impl FromStr for IpNetwork {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::UnsupportedType(format!("not an inet or cidr value: {s:?}"));
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p.parse::<u8>().map_err(|_| bad())?)),
            None => (s, None),
        };
        let addr: IpAddr = addr.trim().parse().map_err(|_| bad())?;
        match prefix {
            Some(p) => IpNetwork::new(addr, p).ok_or_else(bad),
            None => Ok(addr.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_wire_format_round_trips() {
        for i in [
            Interval::default(),
            Interval::new(14, -3, 1_500_000),
            Interval::new(-1, 2, -7),
            Interval::new(i32::MIN, i32::MAX, i64::MIN),
        ] {
            assert_eq!(Interval::from_be_bytes(&i.to_be_bytes()), Some(i));
        }
        // 1 day 2 microseconds, months 3.
        assert_eq!(
            Interval::new(3, 1, 2).to_be_bytes(),
            [0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 3]
        );
        assert_eq!(Interval::from_be_bytes(&[0; 15]), None);
    }

    #[test]
    fn interval_and_duration() {
        let d = Duration::try_from(Interval::new(0, 2, 1_000_000)).unwrap();
        assert_eq!(d, Duration::hours(48) + Duration::seconds(1));
        assert!(Duration::try_from(Interval::new(1, 0, 0)).is_err());
        assert_eq!(
            Interval::try_from(Duration::milliseconds(-1500)).unwrap(),
            Interval::new(0, 0, -1_500_000)
        );
        assert!(Interval::try_from(Duration::MAX).is_err());
    }

    #[test]
    fn network_wire_format_round_trips() {
        for (text, cidr) in [
            ("10.1.2.3", false),
            ("10.0.0.0/8", true),
            ("192.168.1.5/24", false),
            ("::1", false),
            ("2001:db8::/32", true),
            ("fe80::1/64", false),
            ("0.0.0.0/0", true),
        ] {
            let n: IpNetwork = text.parse().unwrap();
            let raw = n.to_pg_bytes(cidr);
            assert_eq!(raw[2], u8::from(cidr));
            assert_eq!(IpNetwork::from_pg_bytes(&raw), Some(n), "{text}");
            assert_eq!(n.to_string(), text);
        }
        assert_eq!(
            "10.0.0.0/8".parse::<IpNetwork>().unwrap().to_pg_bytes(true),
            [2, 8, 1, 4, 10, 0, 0, 0]
        );
        // Malformed: bad family, wrong length, prefix too large.
        assert_eq!(IpNetwork::from_pg_bytes(&[4, 8, 0, 4, 1, 2, 3, 4]), None);
        assert_eq!(IpNetwork::from_pg_bytes(&[2, 8, 0, 4, 1, 2, 3]), None);
        assert_eq!(IpNetwork::from_pg_bytes(&[2, 33, 0, 4, 1, 2, 3, 4]), None);
        assert_eq!(IpNetwork::from_pg_bytes(&[]), None);
    }

    #[test]
    fn network_text_and_ip_addr() {
        assert!("10.0.0.1/33".parse::<IpNetwork>().is_err());
        assert!("::1/129".parse::<IpNetwork>().is_err());
        assert!("nope".parse::<IpNetwork>().is_err());
        let host: IpAddr = "10.0.0.1".parse().unwrap();
        assert_eq!(IpAddr::try_from(IpNetwork::from(host)).unwrap(), host);
        assert!(IpAddr::try_from("10.0.0.0/8".parse::<IpNetwork>().unwrap()).is_err());
        let n: IpNetwork = "10.0.0.1/32".parse().unwrap();
        assert!(n.is_host());
    }
}
