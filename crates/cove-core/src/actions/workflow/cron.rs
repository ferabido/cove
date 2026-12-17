//! Cron expressions of `on.schedule` (five fields: minute, hour, day of month, month, day of week).
//!
//! Each field is a list of `*`, numbers, ranges (`a-b`) and steps (`/n`); months and weekdays may be named
//! (`jan`, `mon`). As in cron, when both the day of the month and the day of the week are restricted, a day
//! matches when either does. Times are UTC. `@hourly`, `@daily`, `@weekly`, `@monthly` and `@yearly` are
//! known.

/// A parsed cron expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    any_day: bool,
    any_weekday: bool,
}

fn field(text: &str, min: u32, max: u32, names: &[&str], name_base: u32) -> Result<(u64, bool), String> {
    let mut mask = 0u64;
    let mut star = false;
    let value = |part: &str| -> Result<u32, String> {
        if let Some(i) = names.iter().position(|n| n.eq_ignore_ascii_case(part)) {
            return Ok(i as u32 + name_base);
        }
        part.parse::<u32>().map_err(|_| format!("`{part}` is no number"))
    };
    for item in text.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => (
                range,
                step.parse::<u32>()
                    .ok()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| format!("`{step}` is no step"))?,
            ),
            None => (item, 1),
        };
        let (from, to) = if range == "*" {
            if step == 1 {
                star = true;
            }
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (value(a)?, value(b)?)
        } else {
            let v = value(range)?;
            (v, if item.contains('/') { max } else { v })
        };
        if from < min || to > max || from > to {
            return Err(format!("`{item}` is out of range {min}-{max}"));
        }
        let mut v = from;
        while v <= to {
            mask |= 1 << v;
            v += step;
        }
    }
    Ok((mask, star))
}

impl Cron {
    /// Parses an expression.
    ///
    /// Errors: the reason, as text.
    pub fn parse(text: &str) -> Result<Cron, String> {
        let text = match text.trim() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            other => other,
        };
        let parts: Vec<&str> = text.split_whitespace().collect();
        if parts.len() != 5 {
            return Err("a cron entry has five fields".to_owned());
        }
        let months = [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ];
        let days = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
        let (minutes, _) = field(parts[0], 0, 59, &[], 0)?;
        let (hours, _) = field(parts[1], 0, 23, &[], 0)?;
        let (dom, any_day) = field(parts[2], 1, 31, &[], 0)?;
        let (month, _) = field(parts[3], 1, 12, &months, 1)?;
        let (mut dow, any_weekday) = field(parts[4], 0, 7, &days, 0)?;
        if dow & (1 << 7) != 0 {
            dow = (dow | 1) & !(1 << 7);
        }
        Ok(Cron {
            minutes,
            hours: hours as u32,
            days: dom as u32,
            months: month as u16,
            weekdays: dow as u8,
            any_day,
            any_weekday,
        })
    }

    fn day_matches(&self, day: u32, weekday: u32) -> bool {
        let by_day = self.days & (1 << day) != 0;
        let by_weekday = self.weekdays & (1 << weekday) != 0;
        match (self.any_day, self.any_weekday) {
            (true, true) => true,
            (true, false) => by_weekday,
            (false, true) => by_day,
            (false, false) => by_day || by_weekday,
        }
    }

    /// The first minute after `after_secs` (Unix seconds) that matches, as Unix seconds; `None` when none
    /// is found in the next eight years (`30 2 31 2 *`).
    pub fn next_after(&self, after_secs: i64) -> Option<i64> {
        let mut minute = after_secs.div_euclid(60) + 1;
        let limit = minute + 8 * 366 * 24 * 60;
        while minute < limit {
            let days = minute.div_euclid(1440);
            let in_day = minute.rem_euclid(1440);
            let (_, month, day) = civil(days);
            let weekday = (days + 4).rem_euclid(7) as u32;
            if self.months & (1 << month) == 0 || !self.day_matches(day, weekday) {
                // Skip to the next day.
                minute = (days + 1) * 1440;
                continue;
            }
            let hour = (in_day / 60) as u32;
            let min = (in_day % 60) as u32;
            if self.hours & (1 << hour) == 0 {
                minute += i64::from(60 - min);
                continue;
            }
            if self.minutes & (1 << min) == 0 {
                minute += 1;
                continue;
            }
            return Some(minute * 60);
        }
        None
    }
}

/// Year, month (1 to 12) and day of the month of a day count since 1970-01-01.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-17 10:20:30 UTC, a Thursday.
    const T: i64 = 1797502830;

    #[test]
    fn expressions_find_their_next_minute() {
        let at = |text: &str| Cron::parse(text).unwrap().next_after(T);
        assert_eq!(at("* * * * *"), Some(1797502860));
        assert_eq!(at("30 10 * * *"), Some(1797503400));
        assert_eq!(at("0 0 * * *"), Some(1797552000));
        assert_eq!(at("*/15 * * * *"), Some(1797503400));
        assert_eq!(at("0 9 * * mon"), Some(1797843600));
        assert_eq!(at("0 9 21 * thu"), Some(1797843600));
    }

    #[test]
    fn bad_expressions_are_refused() {
        for bad in [
            "* * * *",
            "61 * * * *",
            "* 24 * * *",
            "a * * * *",
            "*/0 * * * *",
            "5-1 * * * *",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
        assert!(Cron::parse("@daily").is_ok());
        assert_eq!(Cron::parse("30 2 31 2 *").unwrap().next_after(T), None);
    }
}
