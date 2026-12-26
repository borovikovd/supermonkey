use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, ZonedDateTime};

use super::Millis;

pub const LATER_TODAY_HOUR: i8 = 18;
pub const MORNING_HOUR: i8 = 8;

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
pub struct SnoozeOption {
    pub kind: SnoozeKind,
    pub at: ZonedDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnoozePick {
    pub label: String,
    pub at: Millis,
}

#[must_use]
pub fn resolve_local(tz: &TimeZone, dt: DateTime) -> Option<ZonedDateTime> {
    tz.to_ambiguous_zoned_datetime(dt).compatible().ok()
}

#[must_use]
pub fn snooze_options(now: &ZonedDateTime) -> Vec<SnoozeOption> {
    let tz = now.time_zone();
    let today = now.date();
    let mut out = Vec::with_capacity(3);

    if now.hour() < LATER_TODAY_HOUR
        && let Some(at) = resolve_local(
            tz,
            today.to_datetime(Time::constant(LATER_TODAY_HOUR, 0, 0, 0)),
        )
        && at > *now
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::LaterToday,
            at,
        });
    }

    if let Ok(tomorrow) = today.tomorrow()
        && let Some(at) = resolve_local(
            tz,
            tomorrow.to_datetime(Time::constant(MORNING_HOUR, 0, 0, 0)),
        )
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::TomorrowMorning,
            at,
        });
    }

    let days_to_mon: i64 = match today.weekday() {
        Weekday::Monday => 7,
        Weekday::Tuesday => 6,
        Weekday::Wednesday => 5,
        Weekday::Thursday => 4,
        Weekday::Friday => 3,
        Weekday::Saturday => 2,
        Weekday::Sunday => 1,
    };
    if let Ok(span) = Span::new().try_days(days_to_mon)
        && let Ok(next_mon) = today.checked_add(span)
        && let Some(at) = resolve_local(
            tz,
            next_mon.to_datetime(Time::constant(MORNING_HOUR, 0, 0, 0)),
        )
    {
        out.push(SnoozeOption {
            kind: SnoozeKind::NextWeek,
            at,
        });
    }

    out
}

#[must_use]
pub fn format_datetime(dt: &ZonedDateTime) -> String {
    dt.strftime("%a %b %-d, %-I:%M %p").to_string()
}

#[must_use]
pub fn snooze_picker(text: &str, now: &ZonedDateTime) -> Vec<SnoozePick> {
    let query = text.trim();
    let presets = snooze_options(now);
    if query.is_empty() {
        return presets
            .into_iter()
            .map(|opt| SnoozePick {
                label: format!("{} · {}", opt.kind.title(), format_datetime(&opt.at)),
                at: Millis(opt.at.timestamp().as_millisecond()),
            })
            .collect();
    }

    let mut out = Vec::new();
    if let Some(parsed) = parse_snooze_text(query, now) {
        out.push(SnoozePick {
            label: format_datetime(&parsed),
            at: Millis(parsed.timestamp().as_millisecond()),
        });
    }

    let q_lower = query.to_lowercase();
    for opt in presets {
        if opt.kind.title().to_lowercase().contains(&q_lower) {
            out.push(SnoozePick {
                label: format!("{} · {}", opt.kind.title(), format_datetime(&opt.at)),
                at: Millis(opt.at.timestamp().as_millisecond()),
            });
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Roll {
    Never,
    Day,
    Week,
    Year,
}

#[derive(Debug, Default, Clone, Copy)]
struct Parsed {
    date: Option<Date>,
    time: Option<Time>,
    roll: Option<Roll>,
    relative: Option<SignedDuration>,
    days: Option<i64>,
    months: Option<i64>,
}

#[must_use]
pub fn parse_snooze_text(input: &str, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    let tokens: Vec<String> = input
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let today = now.date();
    let mut parsed = Parsed::default();
    let mut i = 0;
    while i < tokens.len() {
        let consumed = consume_token(&tokens, i, today, &mut parsed)?;
        i += consumed;
    }

    apply_parsed(parsed, now)
}

fn consume_token(tokens: &[String], i: usize, today: Date, parsed: &mut Parsed) -> Option<usize> {
    let tok = tokens.get(i)?.as_str();
    if matches!(tok, "at" | "on" | "next") && i + 1 < tokens.len() {
        if tok == "next"
            && let Some(wd) = parse_weekday(&tokens[i + 1])
        {
            let date = next_weekday(today, wd, true)?;
            set_date(parsed, date, Roll::Never)?;
            return Some(2);
        }
        return Some(1);
    }
    if tok == "in" && i + 2 < tokens.len() {
        return parse_relative(tokens, i + 1, parsed).map(|n| n + 1);
    }
    if let Some(n) = parse_day_word(tok, today, parsed) {
        return Some(n);
    }
    if let Some(n) = parse_iso_date(tok, parsed) {
        return Some(n);
    }
    if let Some(n) = parse_month_day(tokens, i, today, parsed) {
        return Some(n);
    }
    if let Some(n) = parse_time_tokens(tokens, i, parsed) {
        return Some(n);
    }
    None
}

const fn set_date(parsed: &mut Parsed, date: Date, roll: Roll) -> Option<()> {
    if parsed.date.is_some() {
        return None;
    }
    parsed.date = Some(date);
    parsed.roll = Some(roll);
    Some(())
}

const fn set_time(parsed: &mut Parsed, time: Time) -> Option<()> {
    if parsed.time.is_some() {
        return None;
    }
    parsed.time = Some(time);
    Some(())
}

fn parse_relative(tokens: &[String], i: usize, parsed: &mut Parsed) -> Option<usize> {
    let count: u32 = tokens.get(i)?.parse().ok()?;
    if count == 0 {
        return None;
    }
    let unit = tokens.get(i + 1)?.as_str();
    match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => {
            let secs = i64::from(count).checked_mul(60)?;
            parsed.relative = Some(SignedDuration::from_secs(secs));
        }
        "h" | "hr" | "hrs" | "hour" | "hours" => {
            let secs = i64::from(count).checked_mul(3600)?;
            parsed.relative = Some(SignedDuration::from_secs(secs));
        }
        "d" | "day" | "days" => {
            parsed.days = Some(i64::from(count));
        }
        "w" | "wk" | "wks" | "week" | "weeks" => {
            parsed.days = Some(i64::from(count).checked_mul(7)?);
        }
        "mo" | "month" | "months" => {
            parsed.months = Some(i64::from(count));
        }
        _ => return None,
    }
    Some(2)
}

fn parse_day_word(tok: &str, today: Date, parsed: &mut Parsed) -> Option<usize> {
    match tok {
        "today" => set_date(parsed, today, Roll::Never)?,
        "tomorrow" | "tmrw" | "tmr" => {
            let date = today.tomorrow().ok()?;
            set_date(parsed, date, Roll::Never)?;
        }
        "tonight" => {
            set_date(parsed, today, Roll::Never)?;
            set_time(parsed, Time::constant(20, 0, 0, 0))?;
        }
        _ => {
            let wd = parse_weekday(tok)?;
            let date = next_weekday(today, wd, false)?;
            set_date(parsed, date, Roll::Week)?;
        }
    }
    Some(1)
}

pub(crate) fn parse_ymd(tok: &str) -> Option<Date> {
    let mut parts = tok.split(['-', '/']);
    let year: i16 = parts.next()?.parse().ok()?;
    let month: i8 = parts.next()?.parse().ok()?;
    let day: i8 = parts.next()?.parse().ok()?;
    parts
        .next()
        .is_none()
        .then(|| Date::new(year, month, day).ok())
        .flatten()
}

fn parse_iso_date(tok: &str, parsed: &mut Parsed) -> Option<usize> {
    let date = parse_ymd(tok).filter(|d| d.year() >= 1970)?;
    set_date(parsed, date, Roll::Never)?;
    Some(1)
}

fn parse_month_day(tokens: &[String], i: usize, today: Date, parsed: &mut Parsed) -> Option<usize> {
    let first = tokens.get(i)?.as_str();
    let second = tokens.get(i + 1)?.as_str();
    let (month, day, mut consumed) = if let Some(m) = parse_month(first) {
        (m, parse_ordinal_day(second)?, 2)
    } else {
        let d = parse_ordinal_day(first)?;
        (parse_month(second)?, d, 2)
    };
    let (year, roll) = match tokens.get(i + 2).and_then(|s| s.parse::<i16>().ok()) {
        Some(y) if (1970..=2100).contains(&y) => {
            consumed += 1;
            (y, Roll::Never)
        }
        _ => (today.year(), Roll::Year),
    };
    let date = Date::new(year, month, day).ok()?;
    set_date(parsed, date, roll)?;
    Some(consumed)
}

fn parse_time_tokens(tokens: &[String], i: usize, parsed: &mut Parsed) -> Option<usize> {
    let tok = tokens.get(i)?.as_str();
    match tok {
        "morning" => {
            set_time(parsed, Time::constant(MORNING_HOUR, 0, 0, 0))?;
            return Some(1);
        }
        "noon" => {
            set_time(parsed, Time::constant(12, 0, 0, 0))?;
            return Some(1);
        }
        "afternoon" => {
            set_time(parsed, Time::constant(13, 0, 0, 0))?;
            return Some(1);
        }
        "evening" => {
            set_time(parsed, Time::constant(LATER_TODAY_HOUR, 0, 0, 0))?;
            return Some(1);
        }
        "night" => {
            set_time(parsed, Time::constant(20, 0, 0, 0))?;
            return Some(1);
        }
        _ => {}
    }

    if let Some(time) = parse_clock(tok, None) {
        if let Some(ampm) = tokens.get(i + 1).map(String::as_str)
            && matches!(ampm, "am" | "pm")
            && !tok.ends_with("am")
            && !tok.ends_with("pm")
        {
            let adjusted = parse_clock(tok, Some(ampm))?;
            set_time(parsed, adjusted)?;
            return Some(2);
        }
        set_time(parsed, time)?;
        return Some(1);
    }
    None
}

fn parse_clock(tok: &str, suffix: Option<&str>) -> Option<Time> {
    let (num, ampm) = if let Some(rest) = tok.strip_suffix("am") {
        (rest, Some("am"))
    } else if let Some(rest) = tok.strip_suffix("pm") {
        (rest, Some("pm"))
    } else {
        (tok, suffix)
    };
    let (hour, min) = if let Some((h, m)) = num.split_once(':') {
        (h.parse::<i8>().ok()?, m.parse::<i8>().ok()?)
    } else {
        ampm?;
        (num.parse::<i8>().ok()?, 0)
    };
    if !(0..60).contains(&min) {
        return None;
    }
    let hour24 = match ampm {
        Some("am") => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            if hour == 12 { 0 } else { hour }
        }
        Some("pm") => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            if hour == 12 { 12 } else { hour + 12 }
        }
        None => {
            if !(0..24).contains(&hour) {
                return None;
            }
            hour
        }
        Some(_) => return None,
    };
    Time::new(hour24, min, 0, 0).ok()
}

fn apply_parsed(parsed: Parsed, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    let tz = now.time_zone();
    if let Some(delta) = parsed.relative {
        let target = now.checked_add(delta).ok()?;
        if let Some(time) = parsed.time {
            return resolve_local(tz, target.date().to_datetime(time));
        }
        return Some(target);
    }
    if let Some(days) = parsed.days {
        let span = Span::new().try_days(days).ok()?;
        let date = now.date().checked_add(span).ok()?;
        let time = parsed.time.unwrap_or_else(|| now.time());
        return resolve_local(tz, date.to_datetime(time));
    }
    if let Some(months) = parsed.months {
        let span = Span::new().try_months(months).ok()?;
        let date = now.date().checked_add(span).ok()?;
        let time = parsed
            .time
            .unwrap_or_else(|| Time::constant(MORNING_HOUR, 0, 0, 0));
        return resolve_local(tz, date.to_datetime(time));
    }

    let (mut date, roll) = if let Some(d) = parsed.date {
        (d, parsed.roll.unwrap_or(Roll::Never))
    } else {
        parsed.time?;
        (now.date(), Roll::Day)
    };
    let time = parsed
        .time
        .unwrap_or_else(|| Time::constant(MORNING_HOUR, 0, 0, 0));

    let mut dt = resolve_local(tz, date.to_datetime(time))?;
    if dt <= *now {
        date = match roll {
            Roll::Never => return None,
            Roll::Day => date.tomorrow().ok()?,
            Roll::Week => date.checked_add(Span::new().days(7)).ok()?,
            Roll::Year => date.checked_add(Span::new().years(1)).ok()?,
        };
        dt = resolve_local(tz, date.to_datetime(time))?;
    }
    (dt > *now).then_some(dt)
}

fn next_weekday(today: Date, target: Weekday, force_future: bool) -> Option<Date> {
    let cur = i64::from(today.weekday().to_monday_zero_offset());
    let want = i64::from(target.to_monday_zero_offset());
    let mut delta = (want + 7 - cur) % 7;
    if force_future && delta == 0 {
        delta = 7;
    }
    today.checked_add(Span::new().try_days(delta).ok()?).ok()
}

fn parse_weekday(tok: &str) -> Option<Weekday> {
    match tok {
        "mon" | "monday" => Some(Weekday::Monday),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tuesday),
        "wed" | "wednesday" => Some(Weekday::Wednesday),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thursday),
        "fri" | "friday" => Some(Weekday::Friday),
        "sat" | "saturday" => Some(Weekday::Saturday),
        "sun" | "sunday" => Some(Weekday::Sunday),
        _ => None,
    }
}

fn parse_month(tok: &str) -> Option<i8> {
    match tok {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn parse_ordinal_day(tok: &str) -> Option<i8> {
    let digits = tok
        .strip_suffix("st")
        .or_else(|| tok.strip_suffix("nd"))
        .or_else(|| tok.strip_suffix("rd"))
        .or_else(|| tok.strip_suffix("th"))
        .unwrap_or(tok);
    let day: i8 = digits.parse().ok()?;
    (1..=31).contains(&day).then_some(day)
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn ny() -> TimeZone {
        TimeZone::get("America/New_York").unwrap()
    }

    #[test]
    fn presets_before_and_after_six_pm() {
        let morning = date(2026, 11, 2)
            .at(10, 0, 0, 0)
            .to_zoned_datetime(ny())
            .unwrap();
        let opts = snooze_options(&morning);
        assert_eq!(opts.len(), 3, "before 18:00 has 3 presets");
        assert_eq!(format_datetime(&opts[0].at), "Mon Nov 2, 6:00 PM");
        assert_eq!(format_datetime(&opts[1].at), "Tue Nov 3, 8:00 AM");
        assert_eq!(format_datetime(&opts[2].at), "Mon Nov 9, 8:00 AM");

        let evening = date(2026, 11, 2)
            .at(18, 0, 0, 0)
            .to_zoned_datetime(ny())
            .unwrap();
        let opts = snooze_options(&evening);
        assert_eq!(opts.len(), 2, "at 18:00 drops Later today");
        assert_eq!(opts[0].kind, SnoozeKind::TomorrowMorning);
    }

    #[test]
    fn parses_free_text_and_handles_dst_gap() {
        let now = date(2026, 11, 2)
            .at(10, 0, 0, 0)
            .to_zoned_datetime(ny())
            .unwrap();
        let fri = parse_snooze_text("fri 9am", &now).unwrap();
        assert_eq!(format_datetime(&fri), "Fri Nov 6, 9:00 AM");
        let hm = parse_snooze_text("10:05", &now).unwrap();
        assert_eq!(format_datetime(&hm), "Mon Nov 2, 10:05 AM");
        let rel = parse_snooze_text("in 2 hours", &now).unwrap();
        assert_eq!(format_datetime(&rel), "Mon Nov 2, 12:00 PM");

        let spring_gap = date(2026, 3, 8).at(2, 30, 0, 0);
        let resolved = resolve_local(&ny(), spring_gap).unwrap();
        assert_eq!(resolved.hour(), 3, "spring-forward gap moves into 3:xx");
    }

    #[test]
    fn relative_days_keep_the_time_on_the_clock_across_a_clock_change() {
        let before = date(2027, 3, 13)
            .at(10, 0, 0, 0)
            .to_zoned_datetime(ny())
            .unwrap();
        let two_days = parse_snooze_text("in 2 days", &before).unwrap();
        assert_eq!(format_datetime(&two_days), "Mon Mar 15, 10:00 AM");
        let week = parse_snooze_text("in 1 week", &before).unwrap();
        assert_eq!(format_datetime(&week), "Sat Mar 20, 10:00 AM");
        let evening = parse_snooze_text("in 2 days 6pm", &before).unwrap();
        assert_eq!(format_datetime(&evening), "Mon Mar 15, 6:00 PM");
        let hours = parse_snooze_text("in 24 hours", &before).unwrap();
        assert_eq!(format_datetime(&hours), "Sun Mar 14, 11:00 AM");
    }
}
