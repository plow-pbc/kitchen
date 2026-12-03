//! Recurring tickets: when a schedule runs and how its next run is found. The supervisor fires
//! them (`Supervisor::fire_schedules`).
use anyhow::{Context, Result, bail};
use chrono::{Datelike, Duration, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// A fixed interval in seconds.
    Every(u64),
    /// A local wall-clock time on the weekdays in `days`, bit 0 Monday to bit 6 Sunday.
    At { hour: u32, minute: u32, days: u8 },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Skip {
    pub at: u64,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Schedule {
    pub name: String,
    pub when: When,
    pub to: String,
    pub text: String,
    /// Unix seconds when it is next due.
    pub next_run: u64,
    pub last_ticket: Option<String>,
    pub last_skip: Option<Skip>,
    /// Failed cook runs in a row.
    pub failures: u32,
    /// The last ticket whose result `failures` has taken in, so a restart doesn't count it again.
    pub counted: Option<String>,
    pub paused: Option<String>,
}
/// After this many failed cook runs in a row a schedule pauses.
pub const FAILURES: u32 = 3;
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const ALL: u8 = 0b111_1111;
/// The longest `--every`, which keeps every run time a date `schedule ls` can show.
const MAX_EVERY: u64 = 36500 * 86400;

impl When {
    /// Reads `--every`, or `--at` with `--days`, refusing both or neither.
    pub fn parse(every: Option<&str>, at: Option<&str>, days: Option<&str>) -> Result<Self> {
        match (every, at) {
            (Some(every), None) if days.is_none() => {
                let unit = match every.chars().last() {
                    Some('m') => 60,
                    Some('h') => 3600,
                    Some('d') => 86400,
                    _ => {
                        bail!("--every takes a number and a unit m, h or d, such as 30m, 2h or 1d")
                    }
                };
                // The unit is one ASCII byte, so the number is everything before it.
                let n: u64 = every[..every.len() - 1]
                    .parse()
                    .context("--every takes a whole number, such as 30m")?;
                if n == 0 {
                    bail!("--every must be at least 1m");
                }
                match n.checked_mul(unit) {
                    Some(interval) if interval <= MAX_EVERY => Ok(When::Every(interval)),
                    _ => bail!("--every is at most 36500d, about 100 years"),
                }
            }
            (Some(_), None) => bail!("--days goes with --at, not --every"),
            (None, Some(at)) => {
                let digits = at
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| (i == 2) == (b == b':') && (i == 2 || b.is_ascii_digit()));
                let time = NaiveTime::parse_from_str(at, "%H:%M")
                    .ok()
                    .filter(|_| at.len() == 5 && digits)
                    .context("--at takes a 24-hour local time HH:MM, such as 09:00")?;
                let days = match days.unwrap_or("daily") {
                    "daily" => ALL,
                    list => list
                        .split(',')
                        .try_fold(0, |set, part| anyhow::Ok(set | days_in(part)?))?,
                };
                use chrono::Timelike;
                Ok(When::At {
                    hour: time.hour(),
                    minute: time.minute(),
                    days,
                })
            }
            _ => bail!("give exactly one of --every and --at"),
        }
    }
    /// The form `schedule ls` shows, such as `every 30m` or `mon-fri at 09:00`.
    pub fn human(&self) -> String {
        match self {
            When::Every(s) if s % 86400 == 0 => format!("every {}d", s / 86400),
            When::Every(s) if s % 3600 == 0 => format!("every {}h", s / 3600),
            When::Every(s) => format!("every {}m", s / 60),
            When::At { hour, minute, days } => {
                let days = match *days {
                    ALL => "daily".to_owned(),
                    0b001_1111 => "mon-fri".to_owned(),
                    set => DAYS
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| set & (1 << i) != 0)
                        .map(|(_, d)| *d)
                        .collect::<Vec<_>>()
                        .join(","),
                };
                format!("{days} at {hour:02}:{minute:02}")
            }
        }
    }
}
/// One day, or a range such as `mon-fri`, as a set of weekday bits.
fn days_in(part: &str) -> Result<u8> {
    let day = |name: &str| {
        DAYS.iter().position(|d| *d == name).with_context(|| {
            format!("--days takes daily or days such as mon-fri or sat,sun, not {part:?}")
        })
    };
    let (first, last) = match part.split_once('-') {
        Some((a, b)) => (day(a)?, day(b)?),
        None => (day(part)?, day(part)?),
    };
    Ok((0..7)
        .map(|i| (first + i) % 7)
        .take((last + 7 - first) % 7 + 1)
        .fold(0, |set, d| set | 1 << d))
}

/// The run after one due at `due` and fired at `now`; a new or resumed schedule is due now. A
/// late `--every` run counts its interval from now, so a long gap fires once rather than catching up.
pub fn next_run(when: &When, due: u64, now: u64) -> u64 {
    match when {
        When::Every(interval) if due + interval > now => due + interval,
        When::Every(interval) => now + interval,
        When::At { .. } => next_at(&chrono::Local, when, now),
    }
}
/// The first matching local time strictly after `now` in `tz`. A time the clock skips forward
/// over runs at the first instant after the gap; a time the clock repeats runs at its first
/// occurrence only.
pub fn next_at<Tz: TimeZone>(tz: &Tz, when: &When, now: u64) -> u64 {
    let When::At { hour, minute, days } = *when else {
        unreachable!("next_at is for --at schedules")
    };
    let today = tz.timestamp_opt(now as i64, 0).unwrap().date_naive();
    let time = NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
    for day in (0..=8).map(|n| today + Duration::days(n)) {
        if days & (1 << day.weekday().num_days_from_monday()) == 0 {
            continue;
        }
        let wall = day.and_time(time);
        // A gap is at most a few hours, so the first wall-clock minute that exists ends it.
        let first = (0..=24 * 60)
            .find_map(|m| {
                tz.from_local_datetime(&(wall + Duration::minutes(m)))
                    .earliest()
            })
            .expect("a local day has a valid minute");
        let at = first.timestamp() as u64;
        if at > now {
            return at;
        }
    }
    unreachable!("a weekday set that isn't empty matches within eight days")
}

/// A local time as `schedule ls` shows it, such as `2026-12-03T09:00:00-08:00`.
pub fn local(at: u64) -> String {
    let at = chrono::Local.timestamp_opt(at as i64, 0).unwrap();
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}
impl Schedule {
    /// A schedule from `kitchen schedule add`, first due one run after `now`.
    pub fn new(add: &crate::protocol::ScheduleAdd, now: u64) -> Result<Self> {
        let when = When::parse(add.every.as_deref(), add.at.as_deref(), add.days.as_deref())?;
        let name = &add.name;
        if name.is_empty()
            || name.starts_with('-')
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        {
            bail!("a schedule name takes letters, digits, '.', '_' and '-', not starting with '-'");
        }
        Ok(Schedule {
            name: name.clone(),
            next_run: next_run(&when, now, now),
            when,
            to: add.to.clone(),
            text: add.text.clone(),
            last_ticket: None,
            last_skip: None,
            failures: 0,
            counted: None,
            paused: None,
        })
    }
    pub fn public(&self, tickets: &[crate::state::Ticket]) -> Value {
        let last = self.last_ticket.as_ref().map(|id| {
            let state = tickets
                .iter()
                .find(|t| t.id == *id)
                .map(|t| t.status.as_str());
            json!({"id": crate::state::short(id), "state": state})
        });
        let skip = self
            .last_skip
            .as_ref()
            .map(|s| json!({"at": local(s.at), "reason": s.reason}));
        json!({"name": self.name, "when": self.when.human(), "to": self.to,
            "next_run": self.paused.is_none().then(|| local(self.next_run)),
            "last_ticket": last, "last_skip": skip, "failures": self.failures, "paused": self.paused})
    }
}

#[cfg(test)]
mod tests;
