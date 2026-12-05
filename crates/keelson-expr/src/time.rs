//! Dates and times for the expression language: `today()`, `now()`,
//! `days_between`, `hours_between`, `add_days`, `add_hours` and `date`.
//!
//! The language has no clock of its own. The engine puts the current time
//! and the workspace's UTC offset into the bindings under `$clock`, a name no
//! expression can write (`$` is not part of the language), so evaluation stays
//! a pure function of its inputs and tests can fix the time.
//!
//! Values are text: a date is `YYYY-MM-DD`, a datetime is ISO 8601. Stored
//! datetimes are UTC, `YYYY-MM-DDTHH:MM:SSZ`, so text order is time order.
//! Time zones are fixed offsets such as `+08:00`; names like `Asia/Kuala_Lumpur`
//! and daylight saving are not supported.
use super::{err, f, num, ExprError};
use serde_json::{json, Value};

/// The reserved binding that carries the clock.
pub const CLOCK_KEY: &str = "$clock";

/// The current instant and the workspace's offset from UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    /// Milliseconds since 1970-01-01T00:00:00Z.
    pub now_ms: i64,
    /// Minutes east of UTC, e.g. 480 for `+08:00`.
    pub offset_min: i32,
}

impl Clock {
    /// Adds the clock to a bindings object.
    pub fn bind(&self, bindings: &mut Value) {
        if let Some(o) = bindings.as_object_mut() {
            o.insert(CLOCK_KEY.into(), json!({"now_ms": self.now_ms, "offset_min": self.offset_min}));
        }
    }
}

/// `+08:00`, `-05:30` or `Z` as minutes east of UTC.
pub fn parse_offset(s: &str) -> Option<i32> {
    if s == "Z" || s == "z" {
        return Some(0);
    }
    let b = s.as_bytes();
    let sign = match b.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = match b.len() {
        6 if b[3] == b':' => (&s[1..3], &s[4..6]),
        5 => (&s[1..3], &s[3..5]),
        _ => return None,
    };
    if !h.bytes().chain(m.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    if h > 14 || m > 59 {
        return None;
    }
    Some(sign * (h * 60 + m))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The date for a count of days since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn month_days(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// What a date or datetime text says, before any time zone is applied.
struct Parsed {
    days: i64,
    /// Seconds into the day; `None` for a plain date.
    secs: Option<i64>,
    /// Minutes east of UTC, when the text gives one.
    offset: Option<i32>,
}

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse(s: &str) -> Option<Parsed> {
    if s.len() < 10 || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (digits(&s[0..4])?, digits(&s[5..7])?, digits(&s[8..10])?);
    if !(1..=12).contains(&m) || d < 1 || d > month_days(y, m) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if s.len() == 10 {
        return Some(Parsed { days, secs: None, offset: None });
    }
    if b[10] != b'T' && b[10] != b't' {
        return None;
    }
    let rest = &s[11..];
    // the zone, if any, is a trailing Z or a sign after the time
    let (time, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let offset = match zone {
        Some(z) => Some(parse_offset(z)?),
        None => None,
    };
    let (hms, _fraction) = match time.split_once('.') {
        Some((a, frac)) => (a, Some(digits(frac)?)),
        None => (time, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 || parts.iter().any(|p| p.len() != 2) {
        return None;
    }
    let (h, mi) = (digits(parts[0])?, digits(parts[1])?);
    let sec = if parts.len() == 3 { digits(parts[2])? } else { 0 };
    if h > 23 || mi > 59 || sec > 59 || (_fraction.is_some() && parts.len() != 3) {
        return None;
    }
    Some(Parsed { days, secs: Some(h * 3600 + mi * 60 + sec), offset })
}

fn fmt_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn fmt_utc(secs: i64) -> String {
    let (days, sod) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    format!("{}T{:02}:{:02}:{:02}Z", fmt_date(days), sod / 3600, sod % 3600 / 60, sod % 60)
}

fn utc_seconds(s: &str) -> Option<i64> {
    let p = parse(s.trim())?;
    Some(p.days * 86400 + p.secs? - i64::from(p.offset?) * 60)
}

/// A datetime as Keelson stores it: UTC, `YYYY-MM-DDTHH:MM:SSZ`. Takes ISO
/// 8601 with `Z` or an offset (`+08:00`), seconds and fractions optional
/// (fractions are dropped). `None` for anything else, including a datetime
/// with no zone, which cannot be placed in time.
pub fn normalize_datetime(s: &str) -> Option<String> {
    let secs = utc_seconds(s)?;
    let year = civil_from_days(secs.div_euclid(86400)).0;
    if !(1..=9999).contains(&year) {
        return None;
    }
    Some(fmt_utc(secs))
}

/// Formats a datetime with a zone in the workspace's time zone.
pub fn format_datetime(s: &str, offset_min: i32, pattern: &str) -> Option<String> {
    Some(format(T::At(utc_seconds(s)?), i64::from(offset_min), pattern))
}

/// A point on the calendar: a whole day, or an instant.
#[derive(Clone, Copy)]
enum T {
    /// Days since 1970-01-01.
    Day(i64),
    /// Seconds since 1970-01-01T00:00:00Z.
    At(i64),
}

impl T {
    /// The workspace's calendar day this falls on.
    fn local_day(self, off: i64) -> i64 {
        match self {
            T::Day(d) => d,
            T::At(s) => (s + off * 60).div_euclid(86400),
        }
    }
    /// The instant; a plain date counts as its midnight in the workspace.
    fn instant(self, off: i64) -> i64 {
        match self {
            T::Day(d) => d * 86400 - off * 60,
            T::At(s) => s,
        }
    }
}

fn clock(b: &Value) -> (Option<i64>, i64) {
    let c = b.get(CLOCK_KEY);
    let now = c.and_then(|c| c.get("now_ms")).and_then(|v| v.as_i64());
    let off = c.and_then(|c| c.get("offset_min")).and_then(|v| v.as_i64()).unwrap_or(0);
    (now, off)
}

fn arg(name: &str, i: usize, v: &Value, off: i64) -> Result<T, ExprError> {
    let bad = || ExprError(format!("{name}(): argument {} must be a date (YYYY-MM-DD) or a datetime (YYYY-MM-DDTHH:MM:SSZ), got {}", i + 1, crate::kind_of(v)));
    let p = v.as_str().and_then(parse).ok_or_else(bad)?;
    Ok(match p.secs {
        None => T::Day(p.days),
        // a datetime with no zone is read as workspace time
        Some(s) => T::At(p.days * 86400 + s - p.offset.map(|o| o as i64).unwrap_or(off) * 60),
    })
}

fn whole(name: &str, x: f64) -> Result<i64, ExprError> {
    if !x.is_finite() || x.abs() > 1e12 {
        return err(format!("{name}(): the amount is out of range"));
    }
    Ok(x.round() as i64)
}

/// The workspace's local date and time for a point on the calendar.
fn local(t: T, off: i64) -> (i64, i64) {
    match t {
        T::Day(d) => (d, 0),
        T::At(s) => ((s + off * 60).div_euclid(86400), (s + off * 60).rem_euclid(86400)),
    }
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

fn ordinal(d: i64) -> String {
    let suffix = match (d % 10, d % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{d}{suffix}")
}

/// Formats a date with `YYYY MMMM MMM MM M dddd ddd Do DD D HH mm ss`; text in
/// `[brackets]` and every other character is copied as is.
fn format(t: T, off: i64, pattern: &str) -> String {
    let (days, sod) = local(t, off);
    let (y, m, d) = civil_from_days(days);
    let wd = (days + 4).rem_euclid(7) as usize; // 1970-01-01 was a Thursday
    let (h, mi, s) = (sod / 3600, sod % 3600 / 60, sod % 60);
    let month = MONTHS[(m - 1) as usize];
    let mut out = String::new();
    let mut rest = pattern;
    // once no `]` is left, later `[` are plain text: never search again (keeps this linear)
    let mut closes = true;
    'outer: while let Some(c) = rest.chars().next() {
        if c == '[' && closes {
            match rest.find(']') {
                Some(end) => {
                    out.push_str(&rest[1..end]);
                    rest = &rest[end + 1..];
                    continue;
                }
                None => closes = false,
            }
        }
        for tok in ["YYYY", "MMMM", "MMM", "MM", "M", "dddd", "ddd", "Do", "DD", "D", "HH", "mm", "ss"] {
            if let Some(r) = rest.strip_prefix(tok) {
                out.push_str(&match tok {
                    "YYYY" => format!("{y:04}"),
                    "MMMM" => month.to_string(),
                    "MMM" => month[..3].to_string(),
                    "MM" => format!("{m:02}"),
                    "M" => m.to_string(),
                    "dddd" => WEEKDAYS[wd].to_string(),
                    "ddd" => WEEKDAYS[wd][..3].to_string(),
                    "Do" => ordinal(d),
                    "DD" => format!("{d:02}"),
                    "D" => d.to_string(),
                    "HH" => format!("{h:02}"),
                    "mm" => format!("{mi:02}"),
                    _ => format!("{s:02}"),
                });
                rest = r;
                continue 'outer;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The date and time functions. `None` when `name` is not one of them.
pub(crate) fn call(name: &str, a: &[Value], b: &Value) -> Option<Result<Value, ExprError>> {
    let n = match name {
        "today" | "now" => 0,
        "days_between" | "hours_between" | "add_days" | "add_hours" | "date" => 2,
        _ => return None,
    };
    Some(time_call(name, n, a, b))
}

fn time_call(name: &str, n: usize, a: &[Value], b: &Value) -> Result<Value, ExprError> {
    if a.len() != n {
        return err(format!("{name}() takes {n} argument(s)"));
    }
    let (now, off) = clock(b);
    if n == 0 {
        let now = now.ok_or_else(|| ExprError(format!("{name}(): the current time is not available here")))?;
        let secs = now.div_euclid(1000);
        return Ok(json!(if name == "today" { fmt_date(T::At(secs).local_day(off)) } else { fmt_utc(secs) }));
    }
    // a missing value gives a missing value, as everywhere else
    if a.iter().any(|v| v.is_null()) {
        return Ok(Value::Null);
    }
    let x = arg(name, 0, &a[0], off)?;
    Ok(match name {
        "days_between" => json!(arg(name, 1, &a[1], off)?.local_day(off) - x.local_day(off)),
        "hours_between" => num((arg(name, 1, &a[1], off)?.instant(off) - x.instant(off)) as f64 / 3600.0),
        "add_days" => {
            let k = f(&a[1])?;
            match x {
                T::Day(d) => {
                    if k.fract() != 0.0 {
                        return err("add_days(): a date moves by whole days");
                    }
                    json!(fmt_date(d + whole(name, k)?))
                }
                T::At(s) => json!(fmt_utc(s + whole(name, k * 86400.0)?)),
            }
        }
        "add_hours" => json!(fmt_utc(x.instant(off) + whole(name, f(&a[1])? * 3600.0)?)),
        _ => {
            let pattern = a[1].as_str().ok_or_else(|| ExprError("date(): the format must be text, e.g. 'D MMM YYYY'".into()))?;
            json!(format(x, off, pattern))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{eval, eval_traced, parse as parse_expr};

    // 2026-11-29T16:30:00Z: Sunday afternoon in UTC, already Monday 30th at 00:30 in +08:00.
    const NOW: i64 = 1_795_969_800_000;

    fn at(offset_min: i32, fields: Value) -> Value {
        let mut b = fields;
        Clock { now_ms: NOW, offset_min }.bind(&mut b);
        b
    }
    fn run_in(offset_min: i32, src: &str) -> Value {
        eval(&parse_expr(src).unwrap(), &at(offset_min, json!({"d": null}))).unwrap()
    }
    fn run(src: &str) -> Value {
        run_in(480, src)
    }
    fn fails(src: &str) -> String {
        eval(&parse_expr(src).unwrap(), &at(480, json!({}))).unwrap_err().0
    }

    #[test]
    fn an_unclosed_bracket_in_a_long_pattern_stays_fast() {
        let pattern = "[".repeat(200_000);
        let b = at(480, json!({"p": pattern}));
        let started = std::time::Instant::now();
        let out = eval(&parse_expr("date(today(), p)").unwrap(), &b).unwrap();
        assert_eq!(out.as_str().map(|s| s.len()), Some(200_000), "unmatched `[` are copied as is");
        assert!(started.elapsed().as_secs() < 2, "took {:?}", started.elapsed());
    }

    #[test]
    fn the_test_clock_is_what_it_says() {
        assert_eq!(fmt_utc(NOW / 1000), "2026-11-29T16:30:00Z");
    }

    #[test]
    fn civil_round_trip() {
        for d in [-800_000, -1, 0, 1, 59, 60, 11_016, 20_000, 2_932_896] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn today_and_now_use_the_clock_and_the_zone() {
        assert_eq!(run_in(0, "today()"), json!("2026-11-29"));
        assert_eq!(run_in(480, "today()"), json!("2026-11-30"), "+08:00 has crossed midnight");
        assert_eq!(run_in(-600, "today()"), json!("2026-11-29"));
        assert_eq!(run_in(480, "now()"), json!("2026-11-29T16:30:00Z"), "now() is always UTC");
        let none = eval(&parse_expr("today()").unwrap(), &json!({})).unwrap_err().0;
        assert!(none.contains("not available"), "{none}");
    }

    #[test]
    fn days_between_dates_and_datetimes() {
        assert_eq!(run("days_between('2026-01-01', '2026-01-31')"), json!(30));
        assert_eq!(run("days_between('2026-03-01', '2026-02-01')"), json!(-28));
        assert_eq!(run("days_between('2024-02-28', '2024-03-01')"), json!(2), "leap year");
        assert_eq!(run("days_between('2023-02-28', '2023-03-01')"), json!(1));
        assert_eq!(run("days_between('2025-12-31', '2026-01-01')"), json!(1), "year boundary");
        assert_eq!(run("days_between('2000-01-01', '2100-01-01')"), json!(36525));
        // 16:30Z is the next day in +08:00
        assert_eq!(run_in(480, "days_between('2026-11-29', '2026-11-29T16:30:00Z')"), json!(1));
        assert_eq!(run_in(0, "days_between('2026-11-29', '2026-11-29T16:30:00Z')"), json!(0));
        assert_eq!(run_in(480, "days_between(today(), '2026-12-25')"), json!(25));
    }

    #[test]
    fn hours_between_datetimes() {
        assert_eq!(run("hours_between('2026-11-29T01:00:00Z', '2026-11-29T10:30:00Z')"), json!(9.5));
        assert_eq!(run("hours_between('2026-11-29T10:00:00Z', '2026-11-29T09:00:00Z')"), json!(-1));
        assert_eq!(run("hours_between('2026-11-29T08:00:00+08:00', '2026-11-29T00:00:00Z')"), json!(0));
        // a date is midnight in the workspace: 2026-11-29 in +08:00 is 2026-11-28T16:00Z
        assert_eq!(run_in(480, "hours_between('2026-11-29', '2026-11-28T16:00:00Z')"), json!(0));
        assert_eq!(run_in(0, "hours_between('2026-11-29', now())"), json!(16.5));
        assert_eq!(run("hours_between('2024-02-28', '2024-03-01')"), json!(48));
    }

    #[test]
    fn add_days_and_hours() {
        assert_eq!(run("add_days('2026-01-31', 1)"), json!("2026-02-01"));
        assert_eq!(run("add_days('2024-02-28', 1)"), json!("2024-02-29"));
        assert_eq!(run("add_days('2023-02-28', 1)"), json!("2023-03-01"));
        assert_eq!(run("add_days('2026-01-01', -1)"), json!("2025-12-31"));
        assert_eq!(run("add_days('2026-11-29T15:30:00Z', 2)"), json!("2026-12-01T15:30:00Z"));
        assert_eq!(run("add_days('2026-11-29T15:30:00Z', 0.5)"), json!("2026-11-30T03:30:00Z"));
        assert!(fails("add_days('2026-01-01', 0.5)").contains("whole days"));
        assert_eq!(run("add_hours('2026-12-31T23:00:00Z', 2)"), json!("2027-01-01T01:00:00Z"));
        assert_eq!(run("add_hours('2026-01-01T00:00:00Z', -0.5)"), json!("2025-12-31T23:30:00Z"));
        // a date becomes its midnight in the workspace, then moves
        assert_eq!(run_in(480, "add_hours('2026-11-30', 8)"), json!("2026-11-30T00:00:00Z"));
        assert_eq!(run_in(0, "add_hours('2026-11-30', 8)"), json!("2026-11-30T08:00:00Z"));
    }

    #[test]
    fn formatting() {
        assert_eq!(run("date('2026-11-01', 'Do MMMM YYYY')"), json!("1st November 2026"));
        assert_eq!(run("date('2026-11-02', 'Do')"), json!("2nd"));
        assert_eq!(run("date('2026-11-03', 'Do')"), json!("3rd"));
        assert_eq!(run("date('2026-11-11', 'Do')"), json!("11th"));
        assert_eq!(run("date('2026-11-12', 'Do')"), json!("12th"));
        assert_eq!(run("date('2026-11-13', 'Do')"), json!("13th"));
        assert_eq!(run("date('2026-11-21', 'Do')"), json!("21st"));
        assert_eq!(run("date('2026-11-22', 'Do')"), json!("22nd"));
        assert_eq!(run("date('2026-11-27', 'Do')"), json!("27th"));
        assert_eq!(run("date('2026-01-05', 'ddd, D MMM YYYY')"), json!("Mon, 5 Jan 2026"));
        assert_eq!(run("date('2026-01-05', 'dddd DD/MM/YYYY M')"), json!("Monday 05/01/2026 1"));
        assert_eq!(run("date('2024-02-29', 'dddd')"), json!("Thursday"));
        assert_eq!(run("date('1970-01-01', 'dddd')"), json!("Thursday"));
        // datetimes are shown in the workspace zone
        assert_eq!(run_in(480, "date(now(), 'YYYY-MM-DD HH:mm:ss')"), json!("2026-11-30 00:30:00"));
        assert_eq!(run_in(480, "date('2026-11-29T16:05:09Z', 'D MMM HH:mm:ss')"), json!("30 Nov 00:05:09"));
        assert_eq!(run_in(0, "date('2026-11-29T16:05:09Z', 'D MMM HH:mm')"), json!("29 Nov 16:05"));
        assert_eq!(run("date('2026-11-29', '[Due] D MMM')"), json!("Due 29 Nov"));
        assert_eq!(run("date('2026-11-29', 'é:x')"), json!("é:x"));
    }

    #[test]
    fn missing_values_give_missing_values() {
        for src in ["days_between(d, '2026-01-01')", "hours_between('2026-01-01', d)", "add_days(d, 1)", "add_days('2026-01-01', d)", "add_hours(d, 1)", "date(d, 'D')", "date('2026-01-01', d)"] {
            assert_eq!(run(src), Value::Null, "{src}");
        }
        assert_eq!(run("d < today()"), Value::Null);
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        for src in ["days_between('2026-02-30', '2026-03-01')", "days_between('2026-13-01', '2026-03-01')", "add_days('soon', 1)", "add_days(5, 1)", "date('2026-1-1', 'D')", "hours_between('2026-01-01T25:00:00Z', now())", "hours_between('2026-01-01T10:00:00+99:00', now())", "days_between('2026-01-01x', '2026-01-02')", "days_between('２０２６-01-01', '2026-01-02')"] {
            assert!(fails(src).contains("must be a date"), "{src}");
        }
        assert!(fails("add_days('2026-01-01', 'x')").contains("expected number"));
        assert!(fails("date('2026-01-01', 5)").contains("format must be text"));
        assert!(fails("add_days('2026-01-01', 10000000000000 * 10000000000000)").contains("out of range"));
    }

    #[test]
    fn arity_is_checked_when_parsed() {
        for (src, want) in [("today(1)", "today() takes 0 arguments, not 1"), ("now(1, 2)", "now() takes 0 arguments, not 2"), ("if(true, 1)", "if() takes 3 arguments, not 2"), ("days_between('2026-01-01')", "days_between() takes 2 arguments, not 1"), ("date(now())", "date() takes 2 arguments, not 1"), ("add_hours(now(), 1, 2)", "add_hours() takes 2 arguments, not 3")] {
            assert_eq!(parse_expr(src).unwrap_err().0, want);
        }
    }

    #[test]
    fn if_is_lazy_and_needs_exactly_true() {
        assert_eq!(run("if(1 > 0, 'yes', 'no')"), json!("yes"));
        assert_eq!(run("if(1 < 0, 'yes', 'no')"), json!("no"));
        assert_eq!(run("if(d > 0, 'yes', 'no')"), json!("no"), "null picks the second value");
        assert_eq!(run("if(1, 'yes', 'no')"), json!("no"), "only true picks the first");
        // the branch not taken is never worked out: 1/0 and an unknown field would fail
        assert_eq!(run("if(true, 2, 1 / 0)"), json!(2));
        assert_eq!(run("if(false, nosuchfield, 3)"), json!(3));
        assert_eq!(run("if(10001 > 10000, 0.08, 0.06) * 100"), json!(8));
        let (r, t) = eval_traced(&parse_expr("if(true, 2, 1 / 0)").unwrap(), &json!({}));
        assert_eq!(r.unwrap(), json!(2));
        assert!(!t.iter().any(|s| s.source == "1 / 0"), "the untaken branch is not in the trace");
    }

    #[test]
    fn the_trace_shows_date_calls() {
        let b = at(480, json!({"due": "2026-11-20", "status": "Open"}));
        let (r, t) = eval_traced(&parse_expr("status != 'Done' && due < today()").unwrap(), &b);
        assert_eq!(r.unwrap(), json!(true));
        assert!(t.iter().any(|s| s.source == "today()" && s.value == json!("2026-11-30")));
    }

    #[test]
    fn datetimes_are_normalised_to_utc() {
        assert_eq!(normalize_datetime("2026-11-29T15:30:00Z").as_deref(), Some("2026-11-29T15:30:00Z"));
        assert_eq!(normalize_datetime("2026-11-29T23:30:00+08:00").as_deref(), Some("2026-11-29T15:30:00Z"));
        assert_eq!(normalize_datetime("2026-11-30T07:30+08:00").as_deref(), Some("2026-11-29T23:30:00Z"));
        assert_eq!(normalize_datetime("2026-01-01T02:00:00.123456+0300").as_deref(), Some("2025-12-31T23:00:00Z"));
        assert_eq!(normalize_datetime("2026-12-31T22:00:00-05:00").as_deref(), Some("2027-01-01T03:00:00Z"));
        assert_eq!(normalize_datetime("2024-02-29t12:00:00z").as_deref(), Some("2024-02-29T12:00:00Z"));
        for bad in ["2026-11-29", "2026-11-29T15:30:00", "2026-11-29 15:30:00Z", "2026-02-29T00:00:00Z", "2026-11-29T24:00:00Z", "2026-11-29T15:30:60Z", "2026-11-29T15:30.5Z", "2026-11-29T15:30:00+15:00", "0001-01-01T00:00:00+01:00", "now", ""] {
            assert_eq!(normalize_datetime(bad), None, "{bad}");
        }
    }

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+08:00"), Some(480));
        assert_eq!(parse_offset("-05:30"), Some(-330));
        assert_eq!(parse_offset("+0000"), Some(0));
        assert_eq!(parse_offset("Z"), Some(0));
        for bad in ["08:00", "+8:00", "+15:00", "+08:60", "Asia/Kuala_Lumpur", "", "+08:00:00"] {
            assert_eq!(parse_offset(bad), None, "{bad}");
        }
    }
}
