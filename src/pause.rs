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
    let re=regex::Regex::new(r"(?i)resets?\s+(?:at\s+)?(?:(\w{3}\s+\d{1,2}),?\s+(?:at\s+)?)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b(?:\s*\(([^)]+)\)|\s*(UTC))?").ok()?;
    let c = re.captures(detail)?;
    let mut hour: u32 = c[2].parse().ok()?;
    if let Some(ampm) = c.get(4) {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour %= 12;
        if ampm.as_str().eq_ignore_ascii_case("pm") {
            hour += 12;
        }
    }
    let time =
        NaiveTime::from_hms_opt(hour, c.get(3).map_or("0", |v| v.as_str()).parse().ok()?, 0)?;
    let utc = Utc.timestamp_opt(now as i64, 0).single()?;
    let timezone = c.get(5).or(c.get(6)).map(|s| s.as_str());
    let (date, zone) = if let Some(tz) = timezone {
        let tz: chrono_tz::Tz = tz.parse().ok()?;
        (utc.with_timezone(&tz).date_naive(), Some(tz))
    } else {
        (utc.with_timezone(&Local).date_naive(), None)
    };
    let mut date = if let Some(explicit) = c.get(1) {
        NaiveDate::parse_from_str(
            &format!("{} {}", date.year(), explicit.as_str()),
            "%Y %b %d",
        )
        .ok()?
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
        date = if c.get(1).is_some() {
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
