//! Time helpers: [`Timestamp`], a UTC instant stored as `INTEGER` unix milliseconds.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::{Database, Decode, Encode, Type};

const MILLIS_PER_DAY: i64 = 86_400_000;

/// A UTC instant with millisecond precision.
///
/// - In SQL it is an `INTEGER` of milliseconds since 1970-01-01T00:00:00Z (portable, sortable, no time
///   zone in the database).
/// - In text and serde it is RFC 3339 in UTC with milliseconds: `2026-12-13T14:25:01.123Z`. Parsing also
///   accepts an offset (`+01:00`) and up to nine fraction digits (truncated to milliseconds).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    /// 1970-01-01T00:00:00.000Z.
    pub const UNIX_EPOCH: Timestamp = Timestamp(0);

    /// The current time of the system clock.
    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    /// The instant `millis` milliseconds after (or, if negative, before) the unix epoch.
    pub const fn from_unix_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// Milliseconds since the unix epoch, as stored in the database.
    pub const fn as_unix_millis(self) -> i64 {
        self.0
    }

    /// Converts a system time, truncated to milliseconds and saturated at the range of `i64`.
    pub fn from_system_time(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Self(i64::try_from(after.as_millis()).unwrap_or(i64::MAX)),
            Err(before) => {
                // Round towards the past so that truncation never moves an instant forward.
                let before = before.duration();
                let millis = before.as_millis() + u128::from(before.subsec_nanos() % 1_000_000 != 0);
                Self(i64::try_from(millis).map(|m| -m).unwrap_or(i64::MIN))
            }
        }
    }

    /// Converts to a system time.
    pub fn to_system_time(self) -> SystemTime {
        let magnitude = Duration::from_millis(self.0.unsigned_abs());
        if self.0 >= 0 {
            UNIX_EPOCH + magnitude
        } else {
            UNIX_EPOCH - magnitude
        }
    }

    /// `self + duration`, or `None` on overflow.
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let millis = i64::try_from(duration.as_millis()).ok()?;
        self.0.checked_add(millis).map(Self)
    }

    /// `self - duration`, or `None` on overflow.
    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        let millis = i64::try_from(duration.as_millis()).ok()?;
        self.0.checked_sub(millis).map(Self)
    }

    /// The time from `earlier` to `self`, zero if `earlier` is later.
    pub fn saturating_duration_since(self, earlier: Timestamp) -> Duration {
        let millis = self.0.saturating_sub(earlier.0);
        Duration::from_millis(u64::try_from(millis).unwrap_or(0))
    }

    /// The parts of the instant in UTC: year, month, day, hour, minute, second, millisecond.
    fn parts(self) -> (i64, i64, i64, i64, i64, i64, i64) {
        let days = self.0.div_euclid(MILLIS_PER_DAY);
        let in_day = self.0.rem_euclid(MILLIS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let hour = in_day / 3_600_000;
        let minute = in_day / 60_000 % 60;
        let second = in_day / 1_000 % 60;
        (year, month, day, hour, minute, second, in_day % 1_000)
    }

    /// A compact form for file names, to the second: `20261213T142501Z`.
    pub fn to_compact_string(self) -> String {
        let (year, month, day, hour, minute, second, _) = self.parts();
        format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
    }
}

impl fmt::Display for Timestamp {
    /// RFC 3339 in UTC with milliseconds. Years outside 0000..=9999 (which RFC 3339 cannot express) are
    /// written with all their digits and do not parse back.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day, hour, minute, second, millis) = self.parts();
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"
        )
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({self})")
    }
}

/// The text is not an RFC 3339 date and time.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not an RFC 3339 timestamp (like 2026-12-13T14:25:01.123Z)")]
pub struct ParseTimestampError;

impl FromStr for Timestamp {
    type Err = ParseTimestampError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_rfc3339(s.as_bytes()).ok_or(ParseTimestampError)
    }
}

/// `count` ASCII digits at `at` as a number.
fn digits(text: &[u8], at: usize, count: usize) -> Option<i64> {
    let slice = text.get(at..at + count)?;
    slice.iter().try_fold(0i64, |acc, &b| {
        b.is_ascii_digit().then(|| acc * 10 + i64::from(b - b'0'))
    })
}

fn expect(text: &[u8], at: usize, allowed: &[u8]) -> Option<()> {
    allowed.contains(text.get(at)?).then_some(())
}

fn parse_rfc3339(text: &[u8]) -> Option<Timestamp> {
    let year = digits(text, 0, 4)?;
    expect(text, 4, b"-")?;
    let month = digits(text, 5, 2)?;
    expect(text, 7, b"-")?;
    let day = digits(text, 8, 2)?;
    expect(text, 10, b"Tt ")?;
    let hour = digits(text, 11, 2)?;
    expect(text, 13, b":")?;
    let minute = digits(text, 14, 2)?;
    expect(text, 16, b":")?;
    let second = digits(text, 17, 2)?;
    let mut at = 19;

    let mut millis = 0;
    if text.get(at) == Some(&b'.') {
        at += 1;
        let start = at;
        while text.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        let fraction = &text[start..at];
        if fraction.is_empty() || fraction.len() > 9 {
            return None;
        }
        for position in 0..3 {
            millis = millis * 10 + fraction.get(position).map_or(0, |&b| i64::from(b - b'0'));
        }
    }

    let offset_minutes = match *text.get(at)? {
        b'Z' | b'z' => {
            at += 1;
            0
        }
        sign @ (b'+' | b'-') => {
            let hours = digits(text, at + 1, 2)?;
            expect(text, at + 3, b":")?;
            let minutes = digits(text, at + 4, 2)?;
            at += 6;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 60 + minutes;
            if sign == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    if at != text.len() {
        return None;
    }

    let valid = (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 59;
    if !valid {
        return None;
    }
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
        - offset_minutes * 60;
    Some(Timestamp(seconds * 1_000 + millis))
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// The two calendar conversions follow Howard Hinnant's public domain algorithms "days_from_civil" and
// "civil_from_days" (proleptic Gregorian calendar, day 0 = 1970-01-01).

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

impl serde::Serialize for Timestamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Timestamp {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = Timestamp;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an RFC 3339 timestamp")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Timestamp, E> {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(Visitor)
    }
}

impl<DB: Database> Type<DB> for Timestamp
where
    i64: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <i64 as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <i64 as Type<DB>>::compatible(ty)
    }
}

impl<'q, DB: Database> Encode<'q, DB> for Timestamp
where
    i64: Encode<'q, DB>,
{
    fn encode_by_ref(&self, buf: &mut <DB as Database>::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <i64 as Encode<'q, DB>>::encode_by_ref(&self.0, buf)
    }
}

impl<'r, DB: Database> Decode<'r, DB> for Timestamp
where
    i64: Decode<'r, DB>,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        <i64 as Decode<'r, DB>>::decode(value).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn formats_rfc3339_in_utc() {
        assert_eq!(Timestamp::UNIX_EPOCH.to_string(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            Timestamp::from_unix_millis(1_781_360_701_123).to_string(),
            "2026-06-13T14:25:01.123Z"
        );
        assert_eq!(
            Timestamp::from_unix_millis(-1).to_string(),
            "1969-12-31T23:59:59.999Z"
        );
        assert_eq!(
            ts("2024-02-29T23:59:59.999Z").to_string(),
            "2024-02-29T23:59:59.999Z"
        );
        assert_eq!(
            Timestamp::from_unix_millis(1_781_360_701_123).to_compact_string(),
            "20260613T142501Z"
        );
    }

    #[test]
    fn parses_offsets_and_fractions() {
        assert_eq!(ts("1970-01-01T00:00:00Z"), Timestamp::UNIX_EPOCH);
        assert_eq!(ts("2026-12-13T15:25:01+01:00"), ts("2026-12-13T14:25:01Z"));
        assert_eq!(ts("2026-12-13T09:55:01-04:30"), ts("2026-12-13T14:25:01z"));
        assert_eq!(ts("2026-12-13 14:25:01.5Z").as_unix_millis() % 1_000, 500);
        assert_eq!(ts("2026-12-13T14:25:01.123456789Z").as_unix_millis() % 1_000, 123);
        assert_eq!(ts("0000-01-01T00:00:00Z").to_string(), "0000-01-01T00:00:00.000Z");
        assert_eq!(
            ts("9999-12-31T23:59:59.999Z").to_string(),
            "9999-12-31T23:59:59.999Z"
        );
    }

    #[test]
    fn rejects_invalid_text() {
        for text in [
            "",
            "2026-12-13",
            "2026-12-13T14:25:01",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-12-13T24:00:00Z",
            "2026-12-13T14:60:00Z",
            "2026-12-13T14:25:60Z",
            "2026-12-13T14:25:01.Z",
            "2026-12-13T14:25:01.1234567890Z",
            "2026-12-13T14:25:01+1:00",
            "2026-12-13T14:25:01Zjunk",
            "+2026-12-13T14:25:01Z",
        ] {
            assert_eq!(text.parse::<Timestamp>(), Err(ParseTimestampError), "{text}");
        }
    }

    #[test]
    fn round_trips_every_day_of_four_centuries() {
        let start = days_from_civil(1800, 1, 1);
        for days in start..start + 146_097 {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
            let instant = Timestamp::from_unix_millis(days * MILLIS_PER_DAY + 45_296_789);
            assert_eq!(ts(&instant.to_string()), instant);
        }
    }

    #[test]
    fn converts_system_time_and_durations() {
        let instant = Timestamp::from_unix_millis(1_781_360_701_123);
        assert_eq!(Timestamp::from_system_time(instant.to_system_time()), instant);
        let before = Timestamp::from_unix_millis(-1_500);
        assert_eq!(Timestamp::from_system_time(before.to_system_time()), before);
        assert_eq!(
            Timestamp::from_system_time(UNIX_EPOCH - Duration::from_micros(1)),
            Timestamp::from_unix_millis(-1)
        );
        let later = instant.checked_add(Duration::from_secs(2)).unwrap();
        assert_eq!(later.saturating_duration_since(instant), Duration::from_secs(2));
        assert_eq!(instant.saturating_duration_since(later), Duration::ZERO);
        assert_eq!(later.checked_sub(Duration::from_secs(2)), Some(instant));
        assert_eq!(
            Timestamp::from_unix_millis(i64::MAX).checked_add(Duration::from_millis(1)),
            None
        );
        assert!(Timestamp::now() > instant);
    }

    #[test]
    fn serde_uses_rfc3339() {
        let instant = ts("2026-12-13T14:25:01.123Z");
        let json = serde_json::to_string(&instant).unwrap();
        assert_eq!(json, "\"2026-12-13T14:25:01.123Z\"");
        assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), instant);
        assert!(serde_json::from_str::<Timestamp>("\"yesterday\"").is_err());
        assert!(serde_json::from_str::<Timestamp>("12").is_err());
    }
}
