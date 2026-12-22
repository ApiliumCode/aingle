// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! # Timestamp

#[allow(missing_docs)]
mod error;

use std::{
    convert::TryFrom,
    fmt,
    ops::{Add, Sub},
    str::FromStr,
};

use crate::prelude::*;
use time::{format_description::well_known::Rfc3339, Duration as SignedDuration, OffsetDateTime};

pub use error::{TimestampError, TimestampResult};

/// A UTC header timestamp serialized as a pair of signed Unix seconds and
/// a positive nanosecond offset. Peers can supply the full integer ranges,
/// so conversion to a calendar date is fallible. Guests obtain the current
/// time through the host.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, SerializedBytes,
)]
pub struct Timestamp(
    pub i64, // seconds from UNIX Epoch, positive or negative
    pub u32, // nanoseconds, always a positive offset
);

/// Display as RFC3339 Date+Time for sane value ranges (0000-9999AD).  Beyond that, format
/// as (seconds, nanoseconds) tuple (output and parsing of large +/- years is unreliable).
impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Ok(ts) = OffsetDateTime::try_from(self) {
            if (0..=9999).contains(&ts.year()) {
                write!(
                    f,
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                    ts.year(),
                    ts.month() as u8,
                    ts.day(),
                    ts.hour(),
                    ts.minute(),
                    ts.second()
                )?;
                // Header text uses groups of three fractional digits (ms, µs, ns).
                match ts.nanosecond() {
                    0 => {}
                    ns if ns % 1_000_000 == 0 => write!(f, ".{:03}", ns / 1_000_000)?,
                    ns if ns % 1_000 == 0 => write!(f, ".{:06}", ns / 1_000)?,
                    ns => write!(f, ".{ns:09}")?,
                }
                return f.write_str("Z");
            }
        }
        write!(f, "({},{})", self.0, self.1)
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({})", self)
    }
}

/// Convert whole Unix seconds into a header timestamp.
impl From<i64> for Timestamp {
    fn from(secs: i64) -> Self {
        Self(secs, 0)
    }
}

impl From<i32> for Timestamp {
    fn from(secs: i32) -> Self {
        Self(secs.into(), 0)
    }
}

impl From<u32> for Timestamp {
    fn from(secs: u32) -> Self {
        Self(secs.into(), 0)
    }
}

impl From<OffsetDateTime> for Timestamp {
    fn from(t: OffsetDateTime) -> Self {
        Self(t.unix_timestamp(), t.nanosecond())
    }
}

impl From<&OffsetDateTime> for Timestamp {
    fn from(t: &OffsetDateTime) -> Self {
        Self::from(*t)
    }
}

impl TryFrom<Timestamp> for OffsetDateTime {
    type Error = TimestampError;

    fn try_from(t: Timestamp) -> TimestampResult<Self> {
        Self::try_from(&t)
    }
}

impl TryFrom<&Timestamp> for OffsetDateTime {
    type Error = TimestampError;

    fn try_from(t: &Timestamp) -> TimestampResult<Self> {
        Self::from_unix_timestamp(t.0)
            .and_then(|date| date.replace_nanosecond(t.1))
            .map_err(|_| TimestampError::Overflow)
    }
}

impl FromStr for Timestamp {
    type Err = TimestampError;

    fn from_str(t: &str) -> TimestampResult<Self> {
        Ok(OffsetDateTime::parse(t, &Rfc3339)?.into())
    }
}

impl TryFrom<String> for Timestamp {
    type Error = TimestampError;

    fn try_from(t: String) -> Result<Self, Self::Error> {
        Timestamp::from_str(t.as_ref())
    }
}

impl TryFrom<&String> for Timestamp {
    type Error = TimestampError;

    fn try_from(t: &String) -> Result<Self, Self::Error> {
        Timestamp::from_str(t.as_ref())
    }
}

impl TryFrom<&str> for Timestamp {
    type Error = TimestampError;

    fn try_from(t: &str) -> Result<Self, Self::Error> {
        Timestamp::from_str(t)
    }
}

/// Timestamp +/- Into<core::time::Duration>: Anything that can be converted into a
/// core::time::Duration can be used as an overflow-checked offset (unsigned) for a Timestamp.  A
/// core::time::Duration allows only +'ve offsets
impl<D: Into<core::time::Duration>> Add<D> for Timestamp {
    type Output = TimestampResult<Timestamp>;

    fn add(self, rhs: D) -> Self::Output {
        self.checked_add(&rhs.into())
            .ok_or(TimestampError::Overflow)
    }
}

impl<D: Into<core::time::Duration>> Add<D> for &Timestamp {
    type Output = TimestampResult<Timestamp>;

    fn add(self, rhs: D) -> Self::Output {
        self.to_owned() + rhs
    }
}

/// Timestamp - core::time::Duration.
impl<D: Into<core::time::Duration>> Sub<D> for Timestamp {
    type Output = TimestampResult<Timestamp>;

    fn sub(self, rhs: D) -> Self::Output {
        self.checked_sub(&rhs.into())
            .ok_or(TimestampError::Overflow)
    }
}

impl<D: Into<core::time::Duration>> Sub<D> for &Timestamp {
    type Output = TimestampResult<Timestamp>;

    fn sub(self, rhs: D) -> Self::Output {
        self.to_owned() - rhs
    }
}

impl Timestamp {
    /// Normalize signed seconds and nanoseconds, returning None on overflow.
    ///
    /// ```
    /// use aingle_zome_types::prelude::*;
    /// assert_eq!(Timestamp::normalize(0, -1), Some(Timestamp(-1, 999_999_999)));
    /// ```
    pub fn normalize(secs: i64, nanos: i64) -> Option<Timestamp> {
        Some(Timestamp(
            secs.checked_add(nanos.div_euclid(1_000_000_000))?,
            nanos.rem_euclid(1_000_000_000) as u32,
        ))
    }

    /// Retain the signed millisecond range used by existing header comparisons.
    pub fn checked_difference_signed(&self, rhs: &Timestamp) -> Option<SignedDuration> {
        let secs = self.0.checked_sub(rhs.0)?;
        let nanos = i64::from(self.1) - i64::from(rhs.1);
        let diff = SignedDuration::seconds(secs).checked_add(SignedDuration::nanoseconds(nanos))?;
        let limit = i128::from(i64::MAX) * 1_000_000;
        (diff.whole_nanoseconds().abs() <= limit).then_some(diff)
    }

    /// Add a signed duration, returning None on overflow.
    pub fn checked_add_signed(&self, rhs: &SignedDuration) -> Option<Timestamp> {
        Self::normalize(
            self.0.checked_add(rhs.whole_seconds())?,
            i64::from(self.1) + i64::from(rhs.subsec_nanoseconds()),
        )
    }

    /// Subtract a signed duration without negating the minimum representable value.
    pub fn checked_sub_signed(&self, rhs: &SignedDuration) -> Option<Timestamp> {
        Self::normalize(
            self.0.checked_sub(rhs.whole_seconds())?,
            i64::from(self.1) - i64::from(rhs.subsec_nanoseconds()),
        )
    }

    /// Add unsigned core::time::Duration{ secs: u64, nanos: u32 } to a Timestamp.  See:
    /// https://doc.rust-lang.org/src/core/time.rs.html#53-56
    /// ```
    /// use aingle_zome_types::prelude::*;
    ///
    /// assert_eq!( Timestamp::normalize( 0, -3 ).unwrap()
    ///                 .checked_add(&core::time::Duration::from_nanos(2)),
    ///             Some(Timestamp( -1, 999_999_999 )));
    /// assert_eq!( Timestamp::normalize( 0, 0 ).unwrap()
    ///                 .checked_add(&core::time::Duration::from_secs(2_u64.pow(32)-1)),
    ///             Some(Timestamp( 2_i64.pow(32)-1, 0 )));
    /// assert_eq!( Timestamp::normalize( 0, 0 ).unwrap()
    ///                 .checked_add(&core::time::Duration::from_secs(2_u64.pow(63)-1)),
    ///             Some(Timestamp( (2_u64.pow(63)-1) as i64, 0 )));
    /// assert_eq!( Timestamp::normalize( 0, 0 ).unwrap()
    ///                 .checked_add(&core::time::Duration::from_secs(2_u64.pow(63))),
    ///             None);
    /// ```
    pub fn checked_add(&self, rhs: &core::time::Duration) -> Option<Timestamp> {
        Self::normalize(
            self.0.checked_add(i64::try_from(rhs.as_secs()).ok()?)?,
            i64::from(self.1) + i64::from(rhs.subsec_nanos()),
        )
    }

    /// Sub unsigned core::time::Duration{ secs: u64, nanos: u32 } from a Timestamp.
    /// ```
    /// use aingle_zome_types::prelude::*;
    ///
    /// assert_eq!( Timestamp::normalize( 0, 1 ).unwrap()
    ///                 .checked_sub(&core::time::Duration::from_nanos(2)),
    ///             Some(Timestamp( -1, 999_999_999 )));
    /// assert_eq!((Timestamp::normalize( 0, 1 ).unwrap()
    ///             - core::time::Duration::from_nanos(2)),
    ///             Ok(Timestamp( -1, 999_999_999 )));
    /// assert_eq!( Timestamp::normalize( 550, 5_500_000_000 ).unwrap()
    ///                 .checked_sub(&core::time::Duration::from_nanos(2)),
    ///             Some(Timestamp( 555, 499_999_998 )));
    /// ```
    pub fn checked_sub(&self, rhs: &core::time::Duration) -> Option<Timestamp> {
        Self::normalize(
            self.0.checked_sub(i64::try_from(rhs.as_secs()).ok()?)?,
            i64::from(self.1) - i64::from(rhs.subsec_nanos()),
        )
    }

    /// Convert this timestamp to fit into a sqlite integer which is
    /// an i64. The value will be clamped between 0 and i64::MAX.
    pub fn to_sql_ms_lossy(&self) -> i64 {
        use std::time::Duration;
        let s = Duration::from_secs(self.0.max(0) as u64);
        let ms = Duration::from_millis(self.1 as u64);
        let ts = s.checked_add(ms).unwrap_or(s);
        ts.as_millis().clamp(0, i64::MAX as u128) as i64
    }
}

/// Signed distance between two header timestamps, subject to overflow.
impl Sub<Timestamp> for Timestamp {
    type Output = TimestampResult<SignedDuration>;

    fn sub(self, rhs: Timestamp) -> Self::Output {
        self.checked_difference_signed(&rhs)
            .ok_or(TimestampError::Overflow)
    }
}

#[cfg(feature = "full")]
impl rusqlite::ToSql for Timestamp {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(rusqlite::types::ToSqlOutput::Owned(self.0.into()))
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn rfc3339_preserves_utc_offsets_and_fractional_precision() {
        let epoch: Timestamp = "1970-01-01T01:00:00+01:00".parse().unwrap();
        assert_eq!(epoch, Timestamp(0, 0));
        assert_eq!(epoch.to_string(), "1970-01-01T00:00:00Z");
        for (nanos, digits) in [
            (100_000_000, "100"),
            (1_200_000, "001200"),
            (1, "000000001"),
        ] {
            let ts = Timestamp(-1, nanos);
            let text = format!("1969-12-31T23:59:59.{digits}Z");
            assert_eq!(ts.to_string(), text);
            assert_eq!(text.parse::<Timestamp>().unwrap(), ts);
        }
        assert_eq!(Timestamp(0, u32::MAX).to_string(), "(0,4294967295)");
        assert!("2024-02-31T00:00:00Z".parse::<Timestamp>().is_err());
    }

    #[test]
    fn signed_offsets_normalize_across_seconds_and_check_overflow() {
        assert_eq!(
            Timestamp::normalize(0, -1_000_000_001),
            Some(Timestamp(-2, 999_999_999))
        );
        let start = Timestamp(1, 1);
        let end = Timestamp(-1, 999_999_999);
        let offset = (end - start).unwrap();
        assert_eq!(start.checked_add_signed(&offset), Some(end));
        assert_eq!(end.checked_sub_signed(&offset), Some(start));
        assert_eq!(Timestamp(i64::MIN, 0).checked_add_signed(&offset), None);
        assert_eq!(Timestamp(i64::MAX, 0).checked_sub_signed(&offset), None);
        assert_eq!(
            Timestamp(i64::MAX, 0) - Timestamp(0, 0),
            Err(TimestampError::Overflow)
        );
    }

    #[test]
    fn timestamp_distance() {
        let t1 = Timestamp((2_i64.pow(31) + 1) * 86_400, 1_000_000_000);
        let d1: TimestampResult<OffsetDateTime> = t1.try_into();
        assert_eq!(d1, Err(TimestampError::Overflow));

        let t2 = Timestamp(0, 0) + core::time::Duration::new(0, 1);
        assert_eq!(t2, Ok(Timestamp(0, 1)));
    }
}
