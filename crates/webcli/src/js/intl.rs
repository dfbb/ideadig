use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

pub fn system_timezone(tz_override: Option<&str>) -> String {
    if let Some(tz) = tz_override {
        let trimmed = tz.trim();
        if !trimmed.is_empty() && resolve_tz(trimmed).is_ok() {
            return trimmed.to_string();
        }
    }
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string())
}

fn resolve_tz(name: &str) -> Result<TimeZone, String> {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("utc")
        || trimmed.eq_ignore_ascii_case("gmt")
        || trimmed.eq_ignore_ascii_case("etc/utc")
        || trimmed.eq_ignore_ascii_case("etc/gmt")
    {
        return Ok(TimeZone::UTC);
    }
    TimeZone::get(trimmed).map_err(|e| format!("Invalid time zone specified: {trimmed} ({e})"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateTimeFormatOptions {
    pub locale: Option<String>,
    pub time_zone: Option<String>,
    pub year: Option<String>,
    pub month: Option<String>,
    pub day: Option<String>,
    pub weekday: Option<String>,
    pub hour: Option<String>,
    pub minute: Option<String>,
    pub second: Option<String>,
    pub hour12: Option<bool>,
    pub hour_cycle: Option<String>,
    pub time_zone_name: Option<String>,
    pub date_style: Option<String>,
    pub time_style: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DateTimePart {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormattedDateTime {
    pub formatted: String,
    pub parts: Vec<DateTimePart>,
    pub resolved_time_zone: String,
}

const WEEKDAYS_EN_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const WEEKDAYS_EN_LONG: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const WEEKDAYS_EN_NARROW: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];
const MONTHS_EN_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_EN_LONG: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS_ZH_SHORT: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
const WEEKDAYS_ZH_LONG: [&str; 7] = [
    "星期一",
    "星期二",
    "星期三",
    "星期四",
    "星期五",
    "星期六",
    "星期日",
];

fn fmt_num(val: i32, style: &str) -> String {
    match style {
        "2-digit" => format!("{:02}", val % 100),
        _ => val.to_string(),
    }
}

fn fmt_year(year: i16, style: &str) -> String {
    match style {
        "2-digit" => format!("{:02}", year.rem_euclid(100)),
        _ => format!("{year:04}"),
    }
}

fn fmt_month(month: i8, style: &str, is_zh: bool) -> String {
    let idx = (month - 1).clamp(0, 11) as usize;
    match style {
        "2-digit" => format!("{month:02}"),
        "numeric" => month.to_string(),
        "short" => {
            if is_zh {
                format!("{month}月")
            } else {
                MONTHS_EN_SHORT[idx].to_string()
            }
        }
        "long" => {
            if is_zh {
                format!("{month}月")
            } else {
                MONTHS_EN_LONG[idx].to_string()
            }
        }
        "narrow" => {
            if is_zh {
                format!("{month}")
            } else {
                MONTHS_EN_SHORT[idx][..1].to_string()
            }
        }
        _ => format!("{month:02}"),
    }
}

fn fmt_weekday(weekday_mon1: i8, style: &str, is_zh: bool) -> String {
    let idx = (weekday_mon1 - 1).clamp(0, 6) as usize;
    if is_zh {
        return match style {
            "long" => WEEKDAYS_ZH_LONG[idx].to_string(),
            "narrow" => WEEKDAYS_ZH_SHORT[idx].chars().last().unwrap_or('一').to_string(),
            _ => WEEKDAYS_ZH_SHORT[idx].to_string(),
        };
    }
    match style {
        "long" => WEEKDAYS_EN_LONG[idx].to_string(),
        "narrow" => WEEKDAYS_EN_NARROW[idx].to_string(),
        _ => WEEKDAYS_EN_SHORT[idx].to_string(),
    }
}

pub fn format_datetime(
    epoch_ms: f64,
    options_json: &str,
    default_tz: &str,
) -> Result<FormattedDateTime, String> {
    if !epoch_ms.is_finite() {
        return Err("Invalid time value".to_string());
    }
    let mut opts: DateTimeFormatOptions = if options_json.trim().is_empty() {
        DateTimeFormatOptions::default()
    } else {
        serde_json::from_str(options_json).map_err(|e| format!("Invalid Intl options: {e}"))?
    };

    let tz_name = opts
        .time_zone
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_tz);
    let tz = resolve_tz(tz_name)?;

    let ts = Timestamp::from_millisecond(epoch_ms.trunc() as i64)
        .map_err(|e| format!("Timestamp out of range: {e}"))?;
    let zoned = ts.to_zoned_datetime(tz);

    // Apply dateStyle / timeStyle defaults if no explicit fields set
    let has_any_field = opts.year.is_some()
        || opts.month.is_some()
        || opts.day.is_some()
        || opts.weekday.is_some()
        || opts.hour.is_some()
        || opts.minute.is_some()
        || opts.second.is_some()
        || opts.time_zone_name.is_some();

    if let Some(ref ds) = opts.date_style {
        match ds.as_str() {
            "full" => {
                opts.weekday.get_or_insert_with(|| "long".into());
                opts.year.get_or_insert_with(|| "numeric".into());
                opts.month.get_or_insert_with(|| "long".into());
                opts.day.get_or_insert_with(|| "numeric".into());
            }
            "long" => {
                opts.year.get_or_insert_with(|| "numeric".into());
                opts.month.get_or_insert_with(|| "long".into());
                opts.day.get_or_insert_with(|| "numeric".into());
            }
            "medium" => {
                opts.year.get_or_insert_with(|| "numeric".into());
                opts.month.get_or_insert_with(|| "short".into());
                opts.day.get_or_insert_with(|| "numeric".into());
            }
            _ => {
                opts.year.get_or_insert_with(|| "numeric".into());
                opts.month.get_or_insert_with(|| "2-digit".into());
                opts.day.get_or_insert_with(|| "2-digit".into());
            }
        }
    }
    if let Some(ref ts_style) = opts.time_style {
        match ts_style.as_str() {
            "full" | "long" => {
                opts.hour.get_or_insert_with(|| "2-digit".into());
                opts.minute.get_or_insert_with(|| "2-digit".into());
                opts.second.get_or_insert_with(|| "2-digit".into());
                opts.time_zone_name.get_or_insert_with(|| "short".into());
            }
            "medium" => {
                opts.hour.get_or_insert_with(|| "2-digit".into());
                opts.minute.get_or_insert_with(|| "2-digit".into());
                opts.second.get_or_insert_with(|| "2-digit".into());
            }
            _ => {
                opts.hour.get_or_insert_with(|| "2-digit".into());
                opts.minute.get_or_insert_with(|| "2-digit".into());
            }
        }
    }
    if !has_any_field && opts.date_style.is_none() && opts.time_style.is_none() {
        opts.year = Some("numeric".into());
        opts.month = Some("numeric".into());
        opts.day = Some("numeric".into());
    }

    let locale_lc = opts
        .locale
        .as_deref()
        .unwrap_or("en-US")
        .to_ascii_lowercase();
    let is_iso_locale = locale_lc.starts_with("en-ca")
        || locale_lc.starts_with("sv")
        || locale_lc.starts_with("ja-jp")
        || locale_lc.starts_with("ko");
    let is_zh = locale_lc.starts_with("zh");
    let is_en_gb = locale_lc.starts_with("en-gb");

    let mut parts: Vec<DateTimePart> = Vec::new();
    let push_part = |parts: &mut Vec<DateTimePart>, kind: &str, value: String| {
        parts.push(DateTimePart {
            kind: kind.to_string(),
            value,
        });
    };

    if let Some(ref wd) = opts.weekday {
        push_part(
            &mut parts,
            "weekday",
            fmt_weekday(zoned.weekday().to_monday_one_offset(), wd, is_zh),
        );
        if opts.year.is_some() || opts.month.is_some() || opts.day.is_some() {
            push_part(&mut parts, "literal", ", ".to_string());
        }
    }

    let has_date = opts.year.is_some() || opts.month.is_some() || opts.day.is_some();
    if has_date {
        if is_iso_locale || is_zh {
            let sep = if is_zh { "/" } else { "-" };
            let mut need_sep = false;
            if let Some(ref y) = opts.year {
                push_part(&mut parts, "year", fmt_year(zoned.year(), y));
                need_sep = true;
            }
            if let Some(ref m) = opts.month {
                if need_sep {
                    push_part(&mut parts, "literal", sep.to_string());
                }
                let style = if is_iso_locale && m == "numeric" {
                    "2-digit"
                } else {
                    m.as_str()
                };
                push_part(&mut parts, "month", fmt_month(zoned.month(), style, is_zh));
                need_sep = true;
            }
            if let Some(ref d) = opts.day {
                if need_sep {
                    push_part(&mut parts, "literal", sep.to_string());
                }
                let style = if is_iso_locale && d == "numeric" {
                    "2-digit"
                } else {
                    d.as_str()
                };
                push_part(&mut parts, "day", fmt_num(zoned.day() as i32, style));
            }
        } else if is_en_gb {
            let mut need_sep = false;
            if let Some(ref d) = opts.day {
                push_part(&mut parts, "day", fmt_num(zoned.day() as i32, d));
                need_sep = true;
            }
            if let Some(ref m) = opts.month {
                if need_sep {
                    push_part(&mut parts, "literal", "/".to_string());
                }
                push_part(&mut parts, "month", fmt_month(zoned.month(), m, false));
                need_sep = true;
            }
            if let Some(ref y) = opts.year {
                if need_sep {
                    push_part(&mut parts, "literal", "/".to_string());
                }
                push_part(&mut parts, "year", fmt_year(zoned.year(), y));
            }
        } else {
            // Default en-US style: MM/DD/YYYY (or Month DD, YYYY for text month)
            let text_month = matches!(opts.month.as_deref(), Some("short" | "long" | "narrow"));
            let mut need_sep = false;
            if let Some(ref m) = opts.month {
                push_part(&mut parts, "month", fmt_month(zoned.month(), m, false));
                need_sep = true;
            }
            if let Some(ref d) = opts.day {
                if need_sep {
                    push_part(
                        &mut parts,
                        "literal",
                        if text_month { " " } else { "/" }.to_string(),
                    );
                }
                push_part(&mut parts, "day", fmt_num(zoned.day() as i32, d));
                need_sep = true;
            }
            if let Some(ref y) = opts.year {
                if need_sep {
                    push_part(
                        &mut parts,
                        "literal",
                        if text_month { ", " } else { "/" }.to_string(),
                    );
                }
                push_part(&mut parts, "year", fmt_year(zoned.year(), y));
            }
        }
    }

    let has_time = opts.hour.is_some() || opts.minute.is_some() || opts.second.is_some();
    if has_time {
        if has_date || opts.weekday.is_some() {
            push_part(
                &mut parts,
                "literal",
                if is_iso_locale { " " } else { ", " }.to_string(),
            );
        }

        // Determine 12h vs 24h. CRITICAL: hour12: false uses h23 (midnight = '00', never '24').
        let use_12h = match (&opts.hour_cycle, opts.hour12) {
            (Some(hc), _) if hc == "h11" || hc == "h12" => true,
            (Some(hc), _) if hc == "h23" || hc == "h24" => false,
            (_, Some(h12)) => h12,
            (_, None) => !(is_iso_locale || is_zh || is_en_gb),
        };
        let is_h24 = opts.hour_cycle.as_deref() == Some("h24");
        let is_h11 = opts.hour_cycle.as_deref() == Some("h11");

        let raw_hour = zoned.hour() as i32; // 0..=23
        let mut need_colon = false;
        let mut day_period: Option<&'static str> = None;

        if let Some(ref h_style) = opts.hour {
            let display_hour = if use_12h {
                day_period = Some(if raw_hour < 12 { "AM" } else { "PM" });
                let h = raw_hour % 12;
                if is_h11 {
                    h
                } else if h == 0 {
                    12
                } else {
                    h
                }
            } else if is_h24 && raw_hour == 0 {
                24
            } else {
                raw_hour // 0..=23 => '00' at midnight!
            };
            push_part(&mut parts, "hour", fmt_num(display_hour, h_style));
            need_colon = true;
        }
        if let Some(ref min_style) = opts.minute {
            if need_colon {
                push_part(&mut parts, "literal", ":".to_string());
            }
            push_part(
                &mut parts,
                "minute",
                fmt_num(zoned.minute() as i32, if min_style == "numeric" && need_colon { "2-digit" } else { min_style }),
            );
            need_colon = true;
        }
        if let Some(ref sec_style) = opts.second {
            if need_colon {
                push_part(&mut parts, "literal", ":".to_string());
            }
            push_part(
                &mut parts,
                "second",
                fmt_num(zoned.second() as i32, if sec_style == "numeric" && need_colon { "2-digit" } else { sec_style }),
            );
        }
        if let Some(dp) = day_period {
            push_part(&mut parts, "literal", " ".to_string());
            push_part(&mut parts, "dayPeriod", dp.to_string());
        }
    }

    if let Some(ref tzn) = opts.time_zone_name {
        if !parts.is_empty() {
            push_part(&mut parts, "literal", " ".to_string());
        }
        let offset = zoned.offset();
        let secs = offset.seconds();
        let sign = if secs >= 0 { "+" } else { "-" };
        let abs = secs.abs();
        let h = abs / 3600;
        let m = (abs % 3600) / 60;
        let label = match tzn.as_str() {
            "longOffset" | "shortOffset" => {
                if m == 0 && tzn == "shortOffset" {
                    format!("GMT{sign}{h}")
                } else {
                    format!("GMT{sign}{h:02}:{m:02}")
                }
            }
            _ => {
                if tz_name.eq_ignore_ascii_case("utc") || tz_name.eq_ignore_ascii_case("gmt") {
                    "UTC".to_string()
                } else {
                    format!("GMT{sign}{h:02}:{m:02}")
                }
            }
        };
        push_part(&mut parts, "timeZoneName", label);
    }

    let formatted: String = parts.iter().map(|p| p.value.as_str()).collect();
    Ok(FormattedDateTime {
        formatted,
        parts,
        resolved_time_zone: tz_name.to_string(),
    })
}

pub fn locale_compare(a: &str, b: &str, numeric: bool, case_insensitive: bool) -> i32 {
    if !numeric {
        let ord = if case_insensitive {
            a.to_lowercase().cmp(&b.to_lowercase())
        } else {
            a.cmp(b)
        };
        return match ord {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }

    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);

    while i < a_chars.len() && j < b_chars.len() {
        if a_chars[i].is_ascii_digit() && b_chars[j].is_ascii_digit() {
            let a_start = i;
            while i < a_chars.len() && a_chars[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < b_chars.len() && b_chars[j].is_ascii_digit() {
                j += 1;
            }
            let a_str: String = a_chars[a_start..i].iter().collect();
            let b_str: String = b_chars[b_start..j].iter().collect();
            let a_trim = a_str.trim_start_matches('0');
            let b_trim = b_str.trim_start_matches('0');
            let cmp = a_trim.len().cmp(&b_trim.len()).then_with(|| a_trim.cmp(b_trim));
            if cmp != std::cmp::Ordering::Equal {
                return if cmp == std::cmp::Ordering::Less { -1 } else { 1 };
            }
        } else {
            let ca = if case_insensitive {
                a_chars[i].to_ascii_lowercase()
            } else {
                a_chars[i]
            };
            let cb = if case_insensitive {
                b_chars[j].to_ascii_lowercase()
            } else {
                b_chars[j]
            };
            if ca != cb {
                return if ca < cb { -1 } else { 1 };
            }
            i += 1;
            j += 1;
        }
    }

    match (a_chars.len() - i).cmp(&(b_chars.len() - j)) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokyo_midnight_hour12_false_outputs_00_not_24() {
        // 2026-01-01T15:00:00Z == 2026-01-02T00:00:00+09:00
        let ms = Timestamp::from_second(1767279600).unwrap().as_millisecond() as f64;
        let out = format_datetime(
            ms,
            r#"{"locale":"en-US","timeZone":"Asia/Tokyo","hour":"2-digit","hour12":false}"#,
            "UTC",
        )
        .unwrap();
        assert_eq!(out.formatted, "00");
        assert_eq!(out.parts[0].kind, "hour");
        assert_eq!(out.parts[0].value, "00");
    }

    #[test]
    fn numeric_locale_compare_orders_10_after_2() {
        assert!(locale_compare("10", "2", true, false) > 0);
        assert!(locale_compare("item2", "item10", true, false) < 0);
        assert_eq!(locale_compare("item02", "item2", true, false), 0);
    }
}
