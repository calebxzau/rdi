//! Player-facing relative times: 刚刚, 5分钟前, 3小时前, 昨天14:37, 前天14:37, 4天前, 9月27日, 2025年9月27日.
use chrono::{DateTime, Datelike, FixedOffset, Local, Timelike, Utc};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

/// `millis` relative to `now` (both Unix milliseconds), with calendar days in `offset`.
/// A time in the future (a wrong clock) shows as an absolute date; an invalid one as "".
pub fn relative(millis: i64, now: i64, offset: FixedOffset) -> String {
    if millis <= 0 {
        return String::new();
    }
    let (Some(target), Some(today)) = (local(millis, offset), local(now, offset)) else {
        return String::new();
    };
    let elapsed = now - millis;
    let days = (today.date_naive() - target.date_naive()).num_days();
    let clock = format!("{}:{:02}", target.hour(), target.minute());
    match days {
        _ if elapsed < 0 => format!("{}月{}日{clock}", target.month(), target.day()),
        _ if elapsed < MINUTE => "刚刚".into(),
        _ if elapsed < HOUR => format!("{}分钟前", elapsed / MINUTE),
        0 => format!("{}小时前", elapsed / HOUR),
        1 => format!("昨天{clock}"),
        2 => format!("前天{clock}"),
        3..=6 => format!("{days}天前"),
        _ if target.year() == today.year() => format!("{}月{}日", target.month(), target.day()),
        _ => format!("{}年{}月{}日", target.year(), target.month(), target.day()),
    }
}

/// [`relative`] against the current time and time zone.
pub fn relative_now(millis: i64) -> String {
    relative(millis, Utc::now().timestamp_millis(), *Local::now().offset())
}

fn local(millis: i64, offset: FixedOffset) -> Option<DateTime<FixedOffset>> {
    DateTime::from_timestamp_millis(millis).map(|time| time.with_timezone(&offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }
    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, min, 0).unwrap()
            .and_local_timezone(zone()).unwrap().timestamp_millis()
    }

    #[test]
    fn steps_by_elapsed_time_and_calendar_day() {
        let now = at(2026, 11, 27, 15, 0);
        let shown = |millis| relative(millis, now, zone());
        assert_eq!(shown(now - 30_000), "刚刚");
        assert_eq!(shown(now - 5 * MINUTE), "5分钟前");
        assert_eq!(shown(now - 59 * MINUTE), "59分钟前");
        assert_eq!(shown(now - HOUR), "1小时前");
        assert_eq!(shown(at(2026, 11, 27, 0, 1)), "14小时前");
        assert_eq!(shown(at(2026, 11, 26, 14, 37)), "昨天14:37");
        assert_eq!(shown(at(2026, 11, 25, 8, 5)), "前天8:05");
        assert_eq!(shown(at(2026, 11, 24, 23, 0)), "3天前");
        assert_eq!(shown(at(2026, 11, 21, 8, 0)), "6天前");
        assert_eq!(shown(at(2026, 11, 20, 8, 0)), "11月20日");
        assert_eq!(shown(at(2026, 9, 27, 14, 37)), "9月27日");
        assert_eq!(shown(at(2025, 9, 27, 14, 37)), "2025年9月27日");
    }

    #[test]
    fn days_follow_the_calendar_not_24_hours() {
        // At 1:00, 23:00 the evening before is 昨天, not 2小时前.
        let now = at(2026, 11, 27, 1, 0);
        assert_eq!(relative(at(2026, 11, 26, 23, 0), now, zone()), "昨天23:00");
        // Across New Year the previous days still count back.
        let new_year = at(2027, 1, 1, 9, 0);
        assert_eq!(relative(at(2026, 12, 31, 20, 0), new_year, zone()), "昨天20:00");
        assert_eq!(relative(at(2026, 12, 20, 20, 0), new_year, zone()), "2026年12月20日");
    }

    #[test]
    fn future_and_invalid_times() {
        let now = at(2026, 11, 27, 15, 0);
        assert_eq!(relative(at(2026, 11, 27, 15, 10), now, zone()), "11月27日15:10");
        assert_eq!(relative(0, now, zone()), "");
        assert_eq!(relative(-5, now, zone()), "");
        assert_eq!(relative(i64::MAX, now, zone()), "");
    }
}
