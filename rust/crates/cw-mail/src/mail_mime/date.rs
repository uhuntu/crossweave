use super::{py_isspace, py_strip};

const DAYNAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const MONTHNAMES: [&str; 24] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];


/// Python's `int()` on a short string.
pub fn py_int(s: &str) -> Option<i64> {
    let s = py_strip(s);
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i64 = 0;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(10)? as i64;
        value = value.checked_mul(10)?.checked_add(d)?;
    }
    Some(if neg { -value } else { value })
}

/// The fields of a datetime parsed from a mail Date header.
#[derive(Clone, Copy, Debug)]
pub struct MailDate {
    pub fields: [i64; 6],
    /// Offset east of UTC in seconds, or `None` for a naive time (`-0000`).
    pub offset: Option<i64>,
}

/// `email._parseaddr._parsedate_tz`.
fn parsedate_tz(data: &str) -> Option<([i64; 6], Option<i64>)> {
    let mut d: Vec<String> = data
        .split(py_isspace)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if d.is_empty() {
        return None;
    }
    if d[0].ends_with(',') || DAYNAMES.contains(&d[0].to_lowercase().as_str()) {
        d.remove(0);
    } else if let Some(i) = d[0].rfind(',') {
        d[0] = d[0][i + 1..].to_string();
    }
    if d.len() == 3 {
        let stuff: Vec<String> = d[0].split('-').map(str::to_string).collect();
        if stuff.len() == 3 {
            d = stuff.into_iter().chain(d[1..].iter().cloned()).collect();
        }
    }
    if d.len() == 4 {
        let s = d[3].clone();
        let i = s.find('+').or_else(|| s.find('-'));
        match i {
            Some(i) if i > 0 => {
                d[3] = s[..i].to_string();
                d.push(s[i..].to_string());
            }
            _ => d.push(String::new()),
        }
    }
    if d.len() < 5 {
        return None;
    }
    let (mut dd, mut mm, mut yy, mut tm, mut tz) = (
        d[0].clone(),
        d[1].clone(),
        d[2].clone(),
        d[3].clone(),
        d[4].clone(),
    );
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    mm = mm.to_lowercase();
    if !MONTHNAMES.contains(&mm.as_str()) {
        (dd, mm) = (mm, dd.to_lowercase());
        if !MONTHNAMES.contains(&mm.as_str()) {
            return None;
        }
    }
    let mut month = MONTHNAMES.iter().position(|m| *m == mm)? as i64 + 1;
    if month > 12 {
        month -= 12;
    }
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|i| i > 0) {
        (yy, tm) = (tm, yy);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        (yy, tz) = (tz, yy);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    let parts: Vec<&str> = tm.split(':').collect();
    let (thh, tmm, tss) = match parts.len() {
        2 => (parts[0], parts[1], "0"),
        3 => (parts[0], parts[1], parts[2]),
        1 if tm.contains('.') => {
            let dots: Vec<&str> = tm.split('.').collect();
            match dots.len() {
                2 => (dots[0], dots[1], "0"),
                3 => (dots[0], dots[1], dots[2]),
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut year = py_int(&yy)?;
    let (day, hour, minute, second) = (py_int(&dd)?, py_int(thh)?, py_int(tmm)?, py_int(tss)?);
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let tz = tz.to_uppercase();
    let named = [
        ("UT", 0),
        ("UTC", 0),
        ("GMT", 0),
        ("Z", 0),
        ("AST", -400),
        ("ADT", -300),
        ("EST", -500),
        ("EDT", -400),
        ("CST", -600),
        ("CDT", -500),
        ("MST", -700),
        ("MDT", -600),
        ("PST", -800),
        ("PDT", -700),
    ];
    let mut offset = match named.iter().find(|(n, _)| *n == tz) {
        Some((_, v)) => Some(*v as i64),
        None => {
            let v = py_int(&tz);
            if v == Some(0) && tz.starts_with('-') {
                None
            } else {
                v
            }
        }
    };
    if let Some(v) = offset.filter(|v| *v != 0) {
        let (sign, v) = if v < 0 { (-1, -v) } else { (1, v) };
        offset = Some(sign * ((v / 100) * 3600 + (v % 100) * 60));
    }
    Some(([year, month, day, hour, minute, second], offset))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `email.utils.parsedate_to_datetime`, returning `None` where Python raises.
pub fn parsedate_to_datetime(data: &str) -> Option<MailDate> {
    let (fields, offset) = parsedate_tz(data)?;
    let [y, m, d, hh, mm, ss] = fields;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let valid = (1..=9999).contains(&y)
        && (1..=12).contains(&m)
        && d >= 1
        && d <= dim[(m - 1) as usize]
        && (0..24).contains(&hh)
        && (0..60).contains(&mm)
        && (0..60).contains(&ss)
        && offset.is_none_or(|o| o.abs() < 86400);
    valid.then_some(MailDate { fields, offset })
}

impl MailDate {
    /// Seconds since the epoch for an aware time; naive times need local time.
    pub fn utc_timestamp(&self) -> Option<f64> {
        let [y, m, d, hh, mm, ss] = self.fields;
        let secs = days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss;
        self.offset.map(|o| (secs - o) as f64)
    }

    /// `datetime.timestamp()` for a naive local time (CPython `local_to_seconds`, fold 0).
    #[cfg(unix)]
    pub fn local_timestamp(&self) -> Option<f64> {
        let [y, m, d, hh, mm, ss] = self.fields;
        let t = days_from_civil(y, m, d) * 86400 + hh * 3600 + mm * 60 + ss;
        let local = |u: i64| -> Option<i64> {
            let time = libc::time_t::try_from(u).ok()?;
            // SAFETY: localtime_r only writes to the provided tm struct.
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
                return None;
            }
            let (year, mon) = (tm.tm_year as i64 + 1900, tm.tm_mon as i64 + 1);
            Some(
                days_from_civil(year, mon, tm.tm_mday as i64) * 86400
                    + tm.tm_hour as i64 * 3600
                    + tm.tm_min as i64 * 60
                    + tm.tm_sec as i64,
            )
        };
        let a = local(t)? - t;
        let u1 = t - a;
        let t1 = local(u1)?;
        let b = if t1 == t {
            let u2 = u1 - 24 * 3600;
            let b = local(u2)? - u2;
            if a == b {
                return Some(u1 as f64);
            }
            b
        } else {
            t1 - u1
        };
        let u2 = t - b;
        if local(u2)? == t {
            return Some(u2 as f64);
        }
        if t1 == t {
            return Some(u1 as f64);
        }
        Some(u1.max(u2) as f64)
    }

    #[cfg(not(unix))]
    pub fn local_timestamp(&self) -> Option<f64> {
        None
    }

    /// `email.utils.format_datetime`.
    pub fn format(&self) -> String {
        let [y, m, d, hh, mm, ss] = self.fields;
        let weekday = (days_from_civil(y, m, d) + 3).rem_euclid(7) as usize;
        let zone = match self.offset {
            None => "-0000".to_string(),
            Some(o) => {
                let sign = if o < 0 { '-' } else { '+' };
                let o = o.abs();
                format!("{sign}{:02}{:02}", o / 3600, (o % 3600) / 60)
            }
        };
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} {zone}",
            ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][weekday],
            d,
            ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
                [(m - 1) as usize],
            y,
            hh,
            mm,
            ss
        )
    }

    /// The naive local time as `YYYY-MM-DD HH:MM:SS`.
    pub fn local_text(&self) -> String {
        let [y, m, d, hh, mm, ss] = self.fields;
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    }
}

