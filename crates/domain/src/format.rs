//! Short texts in the form Freelens uses.

use std::sync::{PoisonError, RwLock};

use jiff::tz::TimeZone;

static ZONE: RwLock<Option<TimeZone>> = RwLock::new(None);

/// The time zone of all times on the screen.
pub fn zone() -> TimeZone {
    ZONE.read().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(TimeZone::system)
}

/// An empty or unknown name means the zone of the computer.
pub fn set_zone(name: &str) {
    *ZONE.write().unwrap_or_else(PoisonError::into_inner) = TimeZone::get(name).ok().filter(|_| !name.is_empty());
}

pub fn zones() -> Vec<String> {
    jiff::tz::db().available().map(|n| n.to_string()).collect()
}

/// `45s`, `5m12s`, `151m`, `23h`, `3d4h`, `240d`, `2y30d`: two units while the value is small.
pub fn age(seconds: i64) -> String {
    let s = seconds.max(0);
    let (m, h, d) = (s / 60, s / 3600, s / 86400);
    let y = d / 365;
    let pair = |a: i64, au: &str, b: i64, bu: &str| if b == 0 { format!("{a}{au}") } else { format!("{a}{au}{b}{bu}") };
    match () {
        _ if s < 120 => format!("{s}s"),
        _ if m < 10 => pair(m, "m", s % 60, "s"),
        _ if m < 180 => format!("{m}m"),
        _ if h < 8 => pair(h, "h", m % 60, "m"),
        _ if h < 48 => format!("{h}h"),
        _ if d < 8 => pair(d, "d", h % 24, "h"),
        _ if d < 730 => format!("{d}d"),
        _ if y < 8 => pair(y, "y", d % 365, "d"),
        _ => format!("{y}y"),
    }
}

/// The number a Kubernetes quantity such as `250m` or `1.5Gi` stands for.
pub fn quantity(text: &str) -> Option<f64> {
    let text = text.trim();
    let split = text.find(|c: char| !matches!(c, '0'..='9' | '.' | '+' | '-')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let scale = match unit {
        "" => 1.,
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        "Ki" => 1024.,
        "Mi" => 1024f64.powi(2),
        "Gi" => 1024f64.powi(3),
        "Ti" => 1024f64.powi(4),
        "Pi" => 1024f64.powi(5),
        "Ei" => 1024f64.powi(6),
        _ => return text.parse().ok(),
    };
    Some(number.parse::<f64>().ok()? * scale)
}

/// `1.5GiB`
pub fn bytes(value: f64) -> String {
    bytes_with(value, 1)
}

pub fn bytes_with(value: f64, digits: usize) -> String {
    if value < 1024. {
        return format!("{value:.0}B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let (mut value, mut unit) = (value / 1024., "KiB");
    for next in &units[1..] {
        if value < 1024. {
            break;
        }
        value /= 1024.;
        unit = next;
    }
    format!("{value:.digits$}{unit}")
}

/// `2026-10-24T19:09:05+02:00` in the time zone of the system.
pub fn local_time(seconds: i64) -> String {
    let Ok(time) = jiff::Timestamp::from_second(seconds) else { return String::new() };
    time.to_zoned(zone()).strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

#[cfg(test)]
mod tests {
    use super::{age, bytes, quantity};

    #[test]
    fn quantities() {
        for (text, value) in [("250m", 0.25), ("2", 2.), ("1.5Gi", 1610612736.), ("100M", 1e8), ("1e3", 1000.), ("12345n", 12345e-9)] {
            let parsed = quantity(text).unwrap();
            assert!((parsed - value).abs() < value * 1e-9, "{text} is {parsed}");
        }
        for bad in ["", "Gi", "x", "1Zi", "--1"] {
            assert_eq!(quantity(bad), None, "{bad}");
        }
        assert_eq!(bytes(512.), "512B");
        assert_eq!(bytes(1610612736.), "1.5GiB");
        assert_eq!(bytes(5e20), "433.7EiB");
    }

    #[test]
    fn ages() {
        let day = 86400;
        for (seconds, text) in [
            (-5, "0s"),
            (59, "59s"),
            (120, "2m"),
            (312, "5m12s"),
            (151 * 60 + 12, "151m"),
            (4 * 3600 + 60, "4h1m"),
            (47 * 3600, "47h"),
            (3 * day + 4 * 3600, "3d4h"),
            (240 * day, "240d"),
            (800 * day, "2y70d"),
            (9 * 365 * day, "9y"),
        ] {
            assert_eq!(age(seconds), text);
        }
    }
}
