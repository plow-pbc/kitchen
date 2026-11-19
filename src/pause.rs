use chrono::{Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::Value;

pub fn now() -> u64 {
    Utc::now().timestamp().max(0) as u64
}
pub fn reset(payload: &Value, now: u64) -> Option<u64> {
    if let Some(value) = payload["reset_at"].as_u64() {
        return Some(value);
    }
    if let Some(value) = payload["reset_at"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    {
        return Some(value.timestamp().max(0) as u64);
    }
    let detail = payload["error_details"].as_str()?;
    let lower = detail.to_ascii_lowercase();
    let start = lower.find("resets ").or_else(|| lower.find("reset "))?;
    let (_, detail) = detail[start..].split_once(' ')?;
    let detail = detail.trim().strip_prefix("at ").unwrap_or(detail.trim());
    let (clock, timezone) = if let Some((clock, zone)) = detail.split_once(" (") {
        (clock, Some(zone.split_once(')')?.0))
    } else if let Some(clock) = detail.strip_suffix(" UTC") {
        (clock, Some("UTC"))
    } else {
        (detail, None)
    };
    let (explicit, clock) = if clock.starts_with(|c: char| c.is_ascii_alphabetic()) {
        let mut parts = clock.splitn(3, ' ');
        let date = format!("{} {}", parts.next()?, parts.next()?.trim_end_matches(','));
        let clock = parts.next()?;
        (Some(date), clock.strip_prefix("at ").unwrap_or(clock))
    } else {
        (None, clock)
    };
    let mut clock = clock.replace(' ', "");
    if !clock.contains(':') {
        let end = clock
            .find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(clock.len());
        clock.insert_str(end, ":00");
    }
    let time = ["%I:%M%p", "%H:%M"]
        .iter()
        .find_map(|fmt| NaiveTime::parse_from_str(&clock, fmt).ok())?;
    let utc = Utc.timestamp_opt(now as i64, 0).single()?;
    let (date, zone) = if let Some(tz) = timezone {
        let tz: chrono_tz::Tz = tz.parse().ok()?;
        (utc.with_timezone(&tz).date_naive(), Some(tz))
    } else {
        (utc.with_timezone(&Local).date_naive(), None)
    };
    let mut date = if let Some(explicit) = &explicit {
        NaiveDate::parse_from_str(&format!("{} {}", date.year(), explicit), "%Y %b %d").ok()?
    } else {
        date
    };
    for _ in 0..2 {
        let local = date.and_time(time);
        let timestamp = match zone {
            Some(tz) => tz.from_local_datetime(&local).earliest()?.timestamp(),
            None => Local.from_local_datetime(&local).earliest()?.timestamp(),
        };
        if timestamp > now as i64 {
            return Some(timestamp as u64);
        }
        date = if explicit.is_some() {
            date.with_year(date.year() + 1)?
        } else {
            date + Duration::days(1)
        };
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_time_is_explicit_or_parsed_with_timezone() {
        let now = Utc
            .with_ymd_and_hms(2026, 11, 18, 16, 0, 0)
            .unwrap()
            .timestamp() as u64;
        assert_eq!(
            reset(
                &serde_json::json!({"error_details":"Limit reached; resets at 17:00 UTC"}),
                now
            ),
            Some(now + 3600)
        );
        assert_eq!(
            reset(
                &serde_json::json!({"error_details":"You've hit your limit · resets 5pm (UTC)"}),
                now
            ),
            Some(now + 3600)
        );
        assert_eq!(
            reset(
                &serde_json::json!({"error_details":"resets Nov 19 at 9am (America/Los_Angeles)"}),
                now
            ),
            Some(now + 25 * 3600)
        );
        assert_eq!(
            reset(&serde_json::json!({"reset_at":now+1}), now),
            Some(now + 1)
        );
        assert_eq!(
            reset(&serde_json::json!({"error_details":"API failed"}), now),
            None
        );
        assert_eq!(
            reset(
                &serde_json::json!({"error_details":"resets 2026-11-19T09:00:00Z"}),
                now
            ),
            None
        );
    }
}
