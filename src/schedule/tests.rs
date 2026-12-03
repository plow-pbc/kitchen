use super::*;
use chrono::{FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, Utc};

/// US Pacific time in 2026: daylight time from 2026-03-08 10:00 UTC (02:00 PST jumps to 03:00
/// PDT) to 2026-11-01 09:00 UTC (02:00 PDT falls back to 01:00 PST).
#[derive(Clone, Copy, Debug)]
struct Pacific;
const PST: i32 = -8 * 3600;
const PDT: i32 = -7 * 3600;
fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0)
        .unwrap()
        .timestamp() as u64
}
impl TimeZone for Pacific {
    type Offset = FixedOffset;
    fn from_offset(_: &FixedOffset) -> Self {
        Pacific
    }
    fn offset_from_local_date(&self, local: &NaiveDate) -> MappedLocalTime<FixedOffset> {
        self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
    }
    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> MappedLocalTime<FixedOffset> {
        let fits = |offset: i32| {
            let instant = local.and_utc().timestamp() - offset as i64;
            let utc = chrono::DateTime::from_timestamp(instant, 0)
                .unwrap()
                .naive_utc();
            self.offset_from_utc_datetime(&utc).local_minus_utc() == offset
        };
        let found: Vec<_> = [PDT, PST].into_iter().filter(|o| fits(*o)).collect();
        let offset = |o: i32| FixedOffset::east_opt(o).unwrap();
        match found[..] {
            [] => MappedLocalTime::None,
            [one] => MappedLocalTime::Single(offset(one)),
            [first, second] => MappedLocalTime::Ambiguous(offset(first), offset(second)),
            _ => unreachable!(),
        }
    }
    fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
        self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
    }
    fn offset_from_utc_datetime(&self, at: &NaiveDateTime) -> FixedOffset {
        let at = at.and_utc().timestamp() as u64;
        let summer = (utc(2026, 3, 8, 10, 0)..utc(2026, 11, 1, 9, 0)).contains(&at);
        FixedOffset::east_opt(if summer { PDT } else { PST }).unwrap()
    }
}
fn at(spec: &str, days: Option<&str>) -> When {
    When::parse(None, Some(spec), days).unwrap()
}
fn refusal(every: Option<&str>, at: Option<&str>, days: Option<&str>) -> String {
    format!("{:#}", When::parse(every, at, days).unwrap_err())
}

#[test]
fn every_takes_whole_minutes_hours_or_days_from_one_minute() {
    let every = |s| When::parse(Some(s), None, None).unwrap();
    assert_eq!(every("1m"), When::Every(60));
    assert_eq!(every("90m"), When::Every(5400));
    assert_eq!(every("2h"), When::Every(7200));
    assert_eq!(every("1d"), When::Every(86400));
    assert_eq!(every("90m").human(), "every 90m");
    assert_eq!(every("120m").human(), "every 2h");
    assert_eq!(every("1d").human(), "every 1d");
    for short in [
        "0m", "0h", "30s", "1", "m", "-1m", "1.5h", "", "1小时", "2é",
    ] {
        assert!(
            When::parse(Some(short), None, None).is_err(),
            "{short} was accepted"
        );
    }
    assert_eq!(
        refusal(Some("0m"), None, None),
        "--every must be at least 1m"
    );
}

#[test]
fn every_is_at_most_a_hundred_years_and_never_wraps() {
    let longest = When::parse(Some("36500d"), None, None).unwrap();
    assert_eq!(longest, When::Every(36500 * 86400));
    // Its next run is a date `schedule ls` shows.
    let now = utc(2026, 12, 2, 0, 0);
    assert!(local(next_run(&longest, now, now)).starts_with("2126-"));
    // 4611686018427387904m times 60 wraps a u64 to 0 without a checked multiply.
    for long in [
        "36501d",
        "876001h",
        "52560001m",
        "10000000000h",
        "1000000000000d",
        "4611686018427387904m",
        "18446744073709551615m",
    ] {
        assert_eq!(
            refusal(Some(long), None, None),
            "--every is at most 36500d, about 100 years",
            "{long}"
        );
    }
}

#[test]
fn at_takes_a_local_time_and_a_set_of_days() {
    assert_eq!(
        at("09:00", None),
        When::At {
            hour: 9,
            minute: 0,
            days: ALL
        }
    );
    assert_eq!(at("09:00", None).human(), "daily at 09:00");
    assert_eq!(at("09:00", Some("daily")).human(), "daily at 09:00");
    assert_eq!(at("17:45", Some("mon-fri")).human(), "mon-fri at 17:45");
    assert_eq!(at("08:05", Some("sat,sun")).human(), "sat,sun at 08:05");
    assert_eq!(
        at("08:05", Some("fri-mon")).human(),
        "mon,fri,sat,sun at 08:05"
    );
    assert_eq!(
        at("08:05", Some("mon,wed-thu")).human(),
        "mon,wed,thu at 08:05"
    );
    for time in [
        "9:00", " 9:00", "+9:00", "09: 0", "09:+0", "24:00", "09:60", "0900", "09:00:00", "noon",
    ] {
        assert!(
            When::parse(None, Some(time), None).is_err(),
            "{time} was accepted"
        );
    }
    for days in ["", "funday", "mon-", "weekdays", "mon,,fri"] {
        assert!(
            When::parse(None, Some("09:00"), Some(days)).is_err(),
            "{days} was accepted"
        );
    }
}

#[test]
fn exactly_one_of_every_and_at() {
    assert_eq!(
        refusal(None, None, None),
        "give exactly one of --every and --at"
    );
    assert_eq!(
        refusal(Some("1h"), Some("09:00"), None),
        "give exactly one of --every and --at"
    );
    assert_eq!(
        refusal(Some("1h"), None, Some("mon")),
        "--days goes with --at, not --every"
    );
}

#[test]
fn every_counts_from_the_due_time_unless_that_is_already_past() {
    let hour = When::Every(3600);
    assert_eq!(next_run(&hour, 1000, 1000), 4600);
    // On time, and a few seconds late: the cadence holds.
    assert_eq!(next_run(&hour, 4600, 4600), 8200);
    assert_eq!(next_run(&hour, 4600, 4605), 8200);
    // A day late (asleep, or the supervisor was down): one run now, then an hour from now.
    assert_eq!(next_run(&hour, 4600, 90_000), 93_600);
}

#[test]
fn at_finds_the_next_matching_local_time_strictly_after_now() {
    let weekdays = at("09:00", Some("mon-fri"));
    // Tuesday 2026-12-01 12:00 PST: a machine that slept through 09:00 runs once on waking, and
    // the run after that is Wednesday 09:00.
    let tuesday_noon = utc(2026, 12, 1, 20, 0);
    assert_eq!(
        next_at(&Pacific, &weekdays, tuesday_noon),
        utc(2026, 12, 2, 17, 0)
    );
    // Exactly 09:00 is not after 09:00.
    assert_eq!(
        next_at(&Pacific, &weekdays, utc(2026, 12, 2, 17, 0)),
        utc(2026, 12, 3, 17, 0)
    );
    // Friday afternoon goes to Monday.
    assert_eq!(
        next_at(&Pacific, &weekdays, utc(2026, 12, 4, 22, 0)),
        utc(2026, 12, 7, 17, 0)
    );
    // Local midnight crossing: 23:30 Monday PST is Tuesday in UTC, and runs on Monday.
    let late = at("23:30", Some("mon"));
    assert_eq!(
        next_at(&Pacific, &late, utc(2026, 12, 7, 12, 0)),
        utc(2026, 12, 8, 7, 30)
    );
}

#[test]
fn a_skipped_local_time_runs_when_the_clock_jumps_past_it() {
    let daily = at("02:30", None);
    // 2026-03-08 has no 02:30 in Pacific time: 02:00 PST is followed by 03:00 PDT (10:00 UTC).
    let saturday = utc(2026, 3, 7, 11, 0);
    let jump = utc(2026, 3, 8, 10, 0);
    assert_eq!(next_at(&Pacific, &daily, saturday), jump);
    // Once it has run, the next is 02:30 PDT on Monday.
    assert_eq!(next_at(&Pacific, &daily, jump), utc(2026, 3, 9, 9, 30));
}

#[test]
fn a_repeated_local_time_runs_at_its_first_occurrence_only() {
    let daily = at("01:30", None);
    // 2026-11-01 has 01:30 twice: 08:30 UTC in PDT, then 09:30 UTC in PST.
    let first = utc(2026, 11, 1, 8, 30);
    assert_eq!(next_at(&Pacific, &daily, utc(2026, 10, 31, 19, 0)), first);
    // After the first run, the repeat an hour later is not a run: the next is Monday 01:30 PST.
    assert_eq!(next_at(&Pacific, &daily, first), utc(2026, 11, 2, 9, 30));
    assert_eq!(
        next_at(&Pacific, &daily, utc(2026, 11, 1, 9, 0)),
        utc(2026, 11, 2, 9, 30)
    );
}
