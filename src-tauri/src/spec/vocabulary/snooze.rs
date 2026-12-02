use chrono::{
    DateTime, Datelike as _, Days, Duration as ChronoDuration, LocalResult, NaiveDateTime,
    NaiveTime, TimeZone, Timelike as _, Weekday,
};

use super::Millis;

pub const LATER_TODAY_HOUR: u32 = 18;
pub const MORNING_HOUR: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeKind {
    LaterToday,
    TomorrowMorning,
    NextWeek,
}

impl SnoozeKind {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::LaterToday => "Later today",
            Self::TomorrowMorning => "Tomorrow morning",
            Self::NextWeek => "Next week",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozeOption<Tz: TimeZone> {
    pub kind: SnoozeKind,
    pub at: DateTime<Tz>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozePick {
    pub label: String,
    pub at: Millis,
}

#[must_use]
pub fn resolve_local<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<DateTime<Tz>> {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => Some(dt),
        LocalResult::None => {
            for mins in [30_i64, 60, 90, 120] {
                let shifted = naive + ChronoDuration::minutes(mins);
                match tz.from_local_datetime(&shifted) {
                    LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => return Some(dt),
                    LocalResult::None => {}
                }
            }
            for mins in 1_i64..=1440 {
                let shifted = naive + ChronoDuration::minutes(mins);
                match tz.from_local_datetime(&shifted) {
                    LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => return Some(dt),
                    LocalResult::None => {}
                }
            }
            None
        }
    }
}

#[must_use]
pub fn snooze_options<Tz: TimeZone>(now: &DateTime<Tz>) -> Vec<SnoozeOption<Tz>> {
    let tz = now.timezone();
    let today = now.date_naive();
    let mut out = Vec::with_capacity(3);

    if now.hour() < LATER_TODAY_HOUR
        && let Some(time) = NaiveTime::from_hms_opt(LATER_TODAY_HOUR, 0, 0)
        && let Some(at) = resolve_local(&tz, today.and_time(time))
        && at > *now
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::LaterToday,
            at,
        });
    }

    if let Some(tomorrow) = today.checked_add_days(Days::new(1))
        && let Some(time) = NaiveTime::from_hms_opt(MORNING_HOUR, 0, 0)
        && let Some(at) = resolve_local(&tz, tomorrow.and_time(time))
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::TomorrowMorning,
            at,
        });
    }

    let days_to_mon = match today.weekday() {
        Weekday::Mon => 7,
        Weekday::Tue => 6,
        Weekday::Wed => 5,
        Weekday::Thu => 4,
        Weekday::Fri => 3,
        Weekday::Sat => 2,
        Weekday::Sun => 1,
    };
    if let Some(next_mon) = today.checked_add_days(Days::new(days_to_mon))
        && let Some(time) = NaiveTime::from_hms_opt(MORNING_HOUR, 0, 0)
        && let Some(at) = resolve_local(&tz, next_mon.and_time(time))
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::NextWeek,
            at,
        });
    }

    out
}

#[must_use]
pub fn format_datetime<Tz: TimeZone>(dt: &DateTime<Tz>) -> String {
    let (pm, hour12) = dt.hour12();
    let ampm = if pm { "PM" } else { "AM" };
    format!(
        "{} {} {}, {}:{:02} {ampm}",
        weekday_short(dt.weekday()),
        month_short(dt.month()),
        dt.day(),
        hour12,
        dt.minute(),
    )
}

#[must_use]
pub fn snooze_picker<Tz: TimeZone>(
    text: &str,
    now: &DateTime<Tz>,
    typed: Option<DateTime<Tz>>,
) -> Vec<SnoozePick> {
    let query = text.trim();
    let presets = snooze_options(now);
    if query.is_empty() {
        return presets
            .into_iter()
            .map(|opt| SnoozePick {
                label: format!("{} · {}", opt.kind.title(), format_datetime(&opt.at)),
                at: Millis(opt.at.timestamp_millis()),
            })
            .collect();
    }

    let mut out = Vec::new();
    if let Some(parsed) = typed {
        out.push(SnoozePick {
            label: format_datetime(&parsed),
            at: Millis(parsed.timestamp_millis()),
        });
    }

    let q_lower = query.to_lowercase();
    for opt in presets {
        if opt.kind.title().to_lowercase().contains(&q_lower) {
            out.push(SnoozePick {
                label: format!("{} · {}", opt.kind.title(), format_datetime(&opt.at)),
                at: Millis(opt.at.timestamp_millis()),
            });
        }
    }
    out
}

const fn weekday_short(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

const fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

#[cfg(test)]
mod tests {
    use chrono_tz::America::New_York;

    use super::*;

    #[test]
    fn presets_before_and_after_six_pm() {
        let morning = New_York.with_ymd_and_hms(2026, 11, 2, 10, 0, 0).unwrap();
        let opts = snooze_options(&morning);
        assert_eq!(opts.len(), 3, "before 18:00 has 3 presets");
        assert_eq!(format_datetime(&opts[0].at), "Mon Nov 2, 6:00 PM");
        assert_eq!(format_datetime(&opts[1].at), "Tue Nov 3, 8:00 AM");
        assert_eq!(format_datetime(&opts[2].at), "Mon Nov 9, 8:00 AM");

        let evening = New_York.with_ymd_and_hms(2026, 11, 2, 18, 0, 0).unwrap();
        let opts = snooze_options(&evening);
        assert_eq!(opts.len(), 2, "at 18:00 drops Later today");
        assert_eq!(opts[0].kind, SnoozeKind::TomorrowMorning);
    }
}
