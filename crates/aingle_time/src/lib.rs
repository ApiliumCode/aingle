// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! UTC timestamps shared by the graph, WAL and API.
//!
//! The storage encoding ends in `Z`. The DAG v1 and WAL hash inputs end
//! in `+00:00`. Both retain exactly 0, 3, 6 or 9 fractional digits.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    fmt,
    ops::{Add, Sub},
    str::FromStr,
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};
pub use time::{Date, Duration};

const BILLION: u32 = 1_000_000_000;

/// An instant in UTC, including leap seconds present in historical records.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    // Always a UTC whole second. Keeping the fraction separate preserves
    // 23:59:60 without folding it into the following day's first second.
    second: OffsetDateTime,
    nanos: u32,
}

/// A malformed or out-of-range timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError;

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid RFC 3339 timestamp")
    }
}
impl std::error::Error for ParseError {}

impl Timestamp {
    /// Read the current UTC time from the system clock.
    pub fn now() -> Self {
        Self::from_utc(OffsetDateTime::now_utc())
    }

    fn from_utc(utc: OffsetDateTime) -> Self {
        Self {
            second: utc.replace_nanosecond(0).expect("zero nanoseconds"),
            nanos: utc.nanosecond(),
        }
    }

    /// Construct from Unix seconds and a positive fraction. A leap second
    /// uses the preceding :59 with a fraction in 1_000_000_000..2_000_000_000.
    pub fn from_timestamp(seconds: i64, nanos: u32) -> Option<Self> {
        let second = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
        if nanos >= 2 * BILLION || (nanos >= BILLION && second.second() != 59) {
            return None;
        }
        Some(Self { second, nanos })
    }

    /// Whole Unix seconds, rounded toward the past.
    pub fn timestamp(self) -> i64 {
        self.second.unix_timestamp()
    }

    /// Unix milliseconds, rounded toward the past.
    pub fn timestamp_millis(self) -> i64 {
        self.timestamp() * 1_000 + i64::from(self.nanos / 1_000_000)
    }

    /// Unix nanoseconds if the instant fits in a signed 64-bit counter.
    pub fn timestamp_nanos_opt(self) -> Option<i64> {
        (self.second.unix_timestamp_nanos() + i128::from(self.nanos))
            .try_into()
            .ok()
    }

    /// Nanosecond part of the timestamp, including any leap second.
    pub fn timestamp_subsec_nanos(self) -> u32 {
        self.nanos
    }

    /// Microsecond part of the timestamp, including any leap second.
    pub fn timestamp_subsec_micros(self) -> u32 {
        self.nanos / 1_000
    }

    /// Calendar date in UTC.
    pub fn date(self) -> Date {
        self.second.date()
    }

    /// UTC hour, minute and second (possibly 60).
    pub fn as_hms(self) -> (u8, u8, u8) {
        let (h, m, s) = self.second.to_hms();
        (h, m, s + u8::from(self.nanos >= BILLION))
    }

    /// Parse an RFC 3339 timestamp, normalizing the offset to UTC.
    pub fn parse_from_rfc3339(input: &str) -> Result<Self, ParseError> {
        input.parse()
    }

    /// Canonical hash input used by AIngle DAG v1 and WAL entries.
    pub fn to_rfc3339(self) -> String {
        self.render("T", "+00:00")
    }

    /// JSON and binary Serde representation used by persisted AIngle data.
    pub fn to_rfc3339_z(self) -> String {
        self.render("T", "Z")
    }

    fn render(self, separator: &str, suffix: &str) -> String {
        use fmt::Write;
        let (year, month, day) = self.date().to_calendar_date();
        let (h, m, s) = self.as_hms();
        let mut out = String::with_capacity(35);
        if (0..=9999).contains(&year) {
            write!(out, "{year:04}").unwrap();
        } else {
            write!(out, "{year:+05}").unwrap();
        }
        write!(
            out,
            "-{:02}-{day:02}{separator}{h:02}:{m:02}:{s:02}",
            month as u8
        )
        .unwrap();
        let n = self.nanos % BILLION;
        if n != 0 {
            if n.is_multiple_of(1_000_000) {
                write!(out, ".{:03}", n / 1_000_000).unwrap();
            } else if n.is_multiple_of(1_000) {
                write!(out, ".{:06}", n / 1_000).unwrap();
            } else {
                write!(out, ".{n:09}").unwrap();
            }
        }
        out.push_str(suffix);
        out
    }

    /// Shift a UTC timestamp without overflowing the supported calendar.
    pub fn checked_add(self, delta: Duration) -> Option<Self> {
        let mut nanos = i128::from(self.nanos) + delta.whole_nanoseconds();
        let unit = i128::from(BILLION);
        if self.nanos >= BILLION && nanos >= unit {
            if nanos < 2 * unit {
                return Some(Self {
                    second: self.second,
                    nanos: nanos as u32,
                });
            }
            nanos -= unit;
        }
        let seconds = self
            .timestamp()
            .checked_add(nanos.div_euclid(unit).try_into().ok()?)?;
        Self::from_timestamp(seconds, nanos.rem_euclid(unit) as u32)
    }
}

impl FromStr for Timestamp {
    type Err = ParseError;
    fn from_str(input: &str) -> Result<Self, ParseError> {
        // The standard parser folds :60 into :59.999999999. Parse :59 and
        // restore the leap second explicitly instead of changing signed data.
        let mut text = std::borrow::Cow::Borrowed(input);
        // Historical Serde records can contain years outside RFC 3339's
        // four-digit range. Validate month/day against the actual year below.
        let mut extended_year = None;
        if input.starts_with(['+', '-']) {
            let end = input[1..].find('-').ok_or(ParseError)? + 1;
            if !(5..=7).contains(&end) {
                return Err(ParseError);
            }
            extended_year = Some(input[..end].parse::<i32>().map_err(|_| ParseError)?);
            text = format!("2000{}", &input[end..]).into();
        }
        let leap = text.get(17..19) == Some("60");
        if leap {
            text.to_mut().replace_range(17..19, "59");
        }
        let mut dt = OffsetDateTime::parse(&text, &Rfc3339).map_err(|_| ParseError)?;
        if let Some(year) = extended_year {
            dt = dt.replace_year(year).map_err(|_| ParseError)?;
        }
        let mut ts = Self::from_utc(dt.checked_to_offset(UtcOffset::UTC).ok_or(ParseError)?);
        if leap {
            ts.nanos += BILLION;
        }
        Ok(ts)
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339_z())
    }
}
impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render(" ", " UTC"))
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339_z())
    }
}
impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl Add<Duration> for Timestamp {
    type Output = Self;
    fn add(self, delta: Duration) -> Self {
        self.checked_add(delta).expect("UTC timestamp out of range")
    }
}
impl Sub<Duration> for Timestamp {
    type Output = Self;
    fn sub(self, delta: Duration) -> Self {
        self + (-delta)
    }
}

#[cfg(feature = "graphql")]
#[async_graphql::Scalar(
    name = "DateTime",
    specified_by_url = "https://datatracker.ietf.org/doc/html/rfc3339"
)]
impl async_graphql::ScalarType for Timestamp {
    fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
        match value {
            async_graphql::Value::String(s) => Ok(s.parse()?),
            other => Err(async_graphql::InputValueError::expected_type(other)),
        }
    }

    fn to_value(&self) -> async_graphql::Value {
        async_graphql::Value::String(self.to_rfc3339())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_precision_and_canonical_utc_suffix_are_independent() {
        for fraction in ["", ".100", ".100200", ".100200300"] {
            let input = format!("2000-03-01T01:15:00{fraction}+02:30");
            let ts: Timestamp = input.parse().unwrap();
            let utc = format!("2000-02-29T22:45:00{fraction}");
            assert_eq!(ts.to_rfc3339(), format!("{utc}+00:00"));
            let json = serde_json::to_string(&ts).unwrap();
            assert_eq!(json, format!("\"{utc}Z\""));
            assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), ts);
        }
    }

    #[test]
    fn fractions_before_epoch_round_down() {
        let ts = Timestamp::from_timestamp(-1, 999_999_999).unwrap();
        assert_eq!(ts.timestamp(), -1);
        assert_eq!(ts.timestamp_millis(), -1);
        assert_eq!(ts.timestamp_nanos_opt(), Some(-1));
        assert_eq!(ts.to_rfc3339_z(), "1969-12-31T23:59:59.999999999Z");
        assert_eq!((ts + Duration::nanoseconds(1)).timestamp(), 0);
    }

    #[test]
    fn leap_seconds_round_trip_and_sort_before_midnight() {
        let ts: Timestamp = "2016-12-31T23:59:60.125Z".parse().unwrap();
        assert_eq!(ts.timestamp_subsec_nanos(), 1_125_000_000);
        assert_eq!(ts.to_rfc3339_z(), "2016-12-31T23:59:60.125Z");
        assert!(ts > "2016-12-31T23:59:59.999Z".parse().unwrap());
        assert_eq!(
            (ts + Duration::milliseconds(875)).to_rfc3339_z(),
            "2017-01-01T00:00:00Z"
        );
        assert_eq!(
            (ts - Duration::seconds(1)).to_rfc3339_z(),
            "2016-12-31T23:59:59.125Z"
        );
    }

    #[test]
    fn extended_years_survive_storage() {
        for wire in ["-0001-01-01T00:00:00Z", "+10000-04-05T00:00:00Z"] {
            assert_eq!(wire.parse::<Timestamp>().unwrap().to_rfc3339_z(), wire);
        }
    }

    #[test]
    fn invalid_timestamps_are_rejected_without_panics() {
        for invalid in [
            "",
            "2024-01-01",
            "2025-02-29T01:02:03Z",
            "2020-01-01T00:00:00+24:00",
            "2024-01-01T00:00:00",
            "2023-01-01T00:00:00Zjunk",
            "🌍🌍🌍🌍🌍",
            "-999999-01-01T00:00:00+10:00",
        ] {
            assert!(invalid.parse::<Timestamp>().is_err(), "{invalid}");
        }
        assert!(Timestamp::from_timestamp(i64::MAX, 0).is_none());
        assert!(Timestamp::from_timestamp(0, 1_000_000_000).is_none());
    }

    #[cfg(feature = "graphql")]
    #[test]
    fn graphql_preserves_datetime_scalar_and_utc_offset() {
        use async_graphql::{OutputType, ScalarType, Value};
        assert_eq!(<Timestamp as OutputType>::type_name(), "DateTime");
        let ts = Timestamp::parse(Value::String("2020-02-29T01:00:00.120+01:00".into())).unwrap();
        assert_eq!(
            ts.to_value(),
            Value::String("2020-02-29T00:00:00.120+00:00".into())
        );
    }
}
