use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}


pub fn relative_time(ts: f64, now: f64) -> String {
    if ts.is_nan() || ts <= 0.0 {
        return "?".to_string();
    }
    let mut delta = now - ts;
    if delta < 0.0 {
        delta = 0.0;
    }
    if delta < 60.0 {
        return "just now".to_string();
    }
    if delta < 3600.0 {
        return format!("{}m ago", (delta / 60.0) as i64);
    }
    if delta < 86400.0 {
        return format!("{}h ago", (delta / 3600.0) as i64);
    }
    if delta < 30.0 * 86400.0 {
        return format!("{}d ago", (delta / 86400.0) as i64);
    }
    format!("{}mo ago", (delta / (30.0 * 86400.0)) as i64)
}


fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse an ISO-8601 timestamp (`YYYY-MM-DD[T ]HH:MM:SS[.frac][Z|±HH[:]MM]`) to UTC epoch seconds.
pub fn parse_iso_ts(value: &str) -> Option<f64> {
    let s = value.trim();
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if *b.get(4)? != b'-' {
        return None;
    }
    let month: i64 = s.get(5..7)?.parse().ok()?;
    if *b.get(7)? != b'-' {
        return None;
    }
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let sep = *b.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    if *b.get(13)? != b':' {
        return None;
    }
    let min: i64 = s.get(14..16)?.parse().ok()?;
    if *b.get(16)? != b':' {
        return None;
    }
    let sec: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }

    let mut rest = &s[19..];
    let mut frac = 0.0f64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits_len > 0 {
            let frac_str = &after_dot[..digits_len.min(9)];
            if let Ok(num) = frac_str.parse::<u64>() {
                frac = (num as f64) / 10f64.powi(frac_str.len() as i32);
            }
            rest = &after_dot[digits_len..];
        }
    }

    let rest = rest.trim_start();
    let mut tz_offset_secs: i64 = 0;
    if rest.starts_with('Z') || rest.starts_with('z') {
        tz_offset_secs = 0;
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz = &rest[1..];
        let (hh, mm) = if tz.len() >= 5 && tz.as_bytes()[2] == b':' {
            (tz[0..2].parse::<i64>().ok()?, tz[3..5].parse::<i64>().ok()?)
        } else if tz.len() >= 4 && tz.as_bytes()[0..4].iter().all(u8::is_ascii_digit) {
            (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
        } else if tz.len() >= 2 && tz.as_bytes()[0..2].iter().all(u8::is_ascii_digit) {
            (tz[0..2].parse::<i64>().ok()?, 0)
        } else {
            return None;
        };
        tz_offset_secs = sign * (hh * 3600 + mm * 60);
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(secs as f64 + frac)
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalCal {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

fn civil_from_days_utc(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

pub fn local_cal_from_epoch(secs: f64) -> Option<LocalCal> {
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    let whole = secs.floor() as i64;
    #[cfg(unix)]
    unsafe {
        let tt = whole as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&tt, &mut tm).is_null() {
            return Some(LocalCal {
                year: tm.tm_year + 1900,
                month: (tm.tm_mon + 1) as u32,
                day: tm.tm_mday as u32,
                hour: tm.tm_hour as u32,
                min: tm.tm_min as u32,
                sec: tm.tm_sec.clamp(0, 59) as u32,
            });
        }
    }
    let days = whole.div_euclid(86400);
    let rem = whole.rem_euclid(86400);
    let (y, m, d) = civil_from_days_utc(days);
    Some(LocalCal {
        year: y as i32,
        month: m,
        day: d,
        hour: (rem / 3600) as u32,
        min: ((rem % 3600) / 60) as u32,
        sec: (rem % 60) as u32,
    })
}

pub fn epoch_to_utc_cal(whole: i64) -> LocalCal {
    let days = whole.div_euclid(86400);
    let rem = whole.rem_euclid(86400);
    let (y, m, d) = civil_from_days_utc(days);
    LocalCal {
        year: y as i32,
        month: m,
        day: d,
        hour: (rem / 3600) as u32,
        min: ((rem % 3600) / 60) as u32,
        sec: (rem % 60) as u32,
    }
}

pub fn local_iso_seconds_now() -> String {
    let secs = now_epoch_secs().floor() as i64;
    #[cfg(unix)]
    unsafe {
        let tt = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&tt, &mut tm).is_null() {
            let off = tm.tm_gmtoff;
            let sign = if off < 0 { '-' } else { '+' };
            let abs_off = off.abs();
            let oh = abs_off / 3600;
            let om = (abs_off % 3600) / 60;
            return format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{oh:02}:{om:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec.clamp(0, 59)
            );
        }
    }
    let c = epoch_to_utc_cal(secs);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        c.year, c.month, c.day, c.hour, c.min, c.sec
    )
}

pub fn local_cal_now() -> LocalCal {
    local_cal_from_epoch(now_epoch_secs()).unwrap_or(LocalCal {
        year: 1970,
        month: 1,
        day: 1,
        hour: 0,
        min: 0,
        sec: 0,
    })
}

pub fn format_local_ymd_hm(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min
    )
}

pub fn format_local_space_hm(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min
    )
}

pub fn format_local_ymd(cal: &LocalCal) -> String {
    format!("{:04}-{:02}-{:02}", cal.year, cal.month, cal.day)
}

pub fn format_local_hhmm(cal: &LocalCal) -> String {
    format!("{:02}{:02}", cal.hour, cal.min)
}

pub fn format_local_space_hms(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min, cal.sec
    )
}

pub fn parse_since(text: &str) -> Option<f64> {
    if text.len() < 2 {
        return None;
    }
    let (num_part, unit) = text.split_at(text.len() - 1);
    if num_part.is_empty() || !num_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: f64 = num_part.parse().ok()?;
    let mult = match unit {
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        "w" => 7.0 * 86400.0,
        _ => return None,
    };
    Some(n * mult)
}

