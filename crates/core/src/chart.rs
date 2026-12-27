//! The numbers behind a chart over time: axes, gaps and texts. The app draws them.

use jiff::Zoned;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

use crate::details::metrics::Unit;
use crate::format::bytes_with;
use crate::prometheus::{Range, Window};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// The lines of the grid from 0 up. The last one is not under `max`.
pub fn ticks(max: f64, unit: Unit) -> Vec<f64> {
    /// Lines over the zero.
    const MOST: f64 = 5.;
    if !max.is_finite() || max <= 0. {
        return vec![0., 1.];
    }
    let mut scale = 1.;
    // Round numbers of KiB or GiB are not round numbers of bytes.
    while unit == Unit::Bytes && max / scale >= 1024. {
        scale *= 1024.;
    }
    let raw = max / scale / MOST;
    let power = 10f64.powf(raw.log10().floor());
    let mut step = [1., 2., 2.5, 5., 10.].into_iter().map(|n| n * power).find(|s| *s >= raw * 0.999_999).unwrap_or(raw);
    if unit == Unit::Count {
        step = step.ceil().max(1.);
    }
    let count = (max / scale / step * 0.999_999).ceil().max(1.) as usize;
    (0..=count).map(|n| n as f64 * step * scale).collect()
}

pub fn axis_text(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Bytes => bytes_with(value, 1),
        Unit::Count => format!("{value:.0}"),
        Unit::Cores | Unit::Seconds => match value {
            0. => "0".into(),
            v if v < 10. => format!("{v:.3}"),
            v if v < 100. => format!("{v:.2}"),
            v => format!("{v:.1}"),
        },
    }
}

pub fn exact_text(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Bytes => bytes_with(value, 3),
        Unit::Count => format!("{value:.0}"),
        Unit::Seconds => format!("{value:.3} sec"),
        // Two digits that count: 0.0042, but 12 and not 1.2e1.
        Unit::Cores if value > 0. && value < 1. => format!("{value:.*}", (1. - value.log10().floor()).clamp(2., 9.) as usize),
        Unit::Cores => format!("{value:.2}"),
    }
}

fn local(time: i64) -> Option<Zoned> {
    Some(jiff::Timestamp::from_second(time).ok()?.to_zoned(TimeZone::system()))
}

fn print(time: i64, format: &str) -> String {
    local(time).map(|t| t.strftime(format).to_string()).unwrap_or_default()
}

/// The times under the chart, at round local times.
pub fn time_ticks(window: Window) -> Vec<(i64, String)> {
    let length = window.end.saturating_sub(window.start).max(1);
    let (most, format) = match length {
        _ if length <= 4 * HOUR => (6, "%H:%M"),
        _ if length <= DAY => (7, "%H:%M"),
        _ if length < 4 * DAY => (4, "%d, %H:%M"),
        _ if length <= 7 * DAY => (4, "%b %d"),
        _ => (3, "%b %d"),
    };
    let steps = [60, 120, 300, 600, 900, 1800, HOUR, 2 * HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR];
    let step = steps.into_iter().chain((1..).map(|d| d * DAY)).find(|s| length / s < most).unwrap_or(DAY);
    // Midnight is a round time in the zone of the user, not in UTC.
    let shift = local(window.start).map_or(0, |t| i64::from(t.offset().seconds()));
    let first = window.start + (step - (window.start + shift).rem_euclid(step)) % step;
    (0..=most).map(|n| first + n * step).filter(|t| *t <= window.end).map(|t| (t, print(t, format))).collect()
}

/// `Oct 24, 19:09`
pub fn point_time(time: i64) -> String {
    print(time, "%b %d, %H:%M")
}

/// Whether the chart has bars. A long range has one line with steps.
pub fn has_bars(window: Window) -> bool {
    window.step < HOUR && window.end - window.start < DAY
}

/// Parts without a gap. A gap is where at least one number is missing.
pub fn parts(points: &[(i64, f64)], step: i64) -> impl Iterator<Item = &[(i64, f64)]> {
    points.chunk_by(move |a, b| (b.0 - a.0) * 2 <= step * 3)
}

/// The text of a range in the menu, or its times when the user chose them.
pub fn range_title(range: Range) -> String {
    match range {
        Range::Last(seconds) => RANGES.iter().find(|(s, _)| *s == seconds).map_or_else(|| format!("{seconds} seconds"), |(_, title)| (*title).into()),
        Range::Between(start, end) => format!("{} - {}", print(start, "%d/%m/%Y %H:%M"), print(end, "%d/%m/%Y %H:%M")),
    }
}

pub const RANGES: [(i64, &str); 6] = [(300, "5 minutes"), (1800, "30 minutes"), (HOUR, "1 hour"), (2 * HOUR, "2 hours"), (4 * HOUR, "4 hours"), (DAY, "24 hours")];

/// `2026-10-24T19:09`, the form of the fields of a range.
pub fn field_time(time: i64) -> String {
    print(time, "%Y-%m-%dT%H:%M")
}

/// Reads the two fields of a range in local time.
pub fn read_range(start: &str, end: &str, now: i64) -> Result<Range, String> {
    let read = |name: &str, text: &str| {
        if text.trim().is_empty() {
            return Err(format!("{name} date is required"));
        }
        let time = text.trim().parse::<DateTime>().ok().and_then(|t| t.to_zoned(TimeZone::system()).ok());
        time.map(|t| t.timestamp().as_second()).ok_or_else(|| format!("{name} date is invalid"))
    };
    let (start, end) = (read("Start", start)?, read("End", end)?);
    if start >= end {
        return Err("Start date must be before end date".into());
    }
    if end > now {
        return Err("End date cannot be in the future".into());
    }
    Ok(Range::Between(start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid() {
        assert_eq!(ticks(0.9, Unit::Cores), [0., 0.2, 0.4, 0.6000000000000001, 0.8, 1.]);
        assert_eq!(ticks(110., Unit::Count).last(), Some(&125.));
        assert_eq!(ticks(3., Unit::Count), [0., 1., 2., 3.]);
        assert_eq!(ticks(3. * 1048576., Unit::Bytes).iter().map(|v| axis_text(*v, Unit::Bytes)).collect::<Vec<_>>(), ["0B", "1.0MiB", "2.0MiB", "3.0MiB"]);
        for bad in [0., -1., f64::NAN, f64::INFINITY] {
            assert_eq!(ticks(bad, Unit::Cores), [0., 1.]);
        }
        for value in [1e-12, 0.1, 7., 1023., 1024., 1e15] {
            let ticks = ticks(value, Unit::Bytes);
            assert!((2..=6).contains(&ticks.len()) && ticks.last() >= Some(&value), "{value}: {ticks:?}");
        }
    }

    #[test]
    fn texts() {
        assert_eq!([0., 0.5, 12., 250.].map(|v| axis_text(v, Unit::Cores)), ["0", "0.500", "12.00", "250.0"]);
        assert_eq!([0., 0.0042, 0.37, 1.5].map(|v| exact_text(v, Unit::Cores)), ["0.00", "0.0042", "0.37", "1.50"]);
        assert_eq!(exact_text(1536., Unit::Bytes), "1.500KiB");
    }

    #[test]
    fn times() {
        let end = 1_700_000_000;
        for length in [300, 1800, HOUR, 4 * HOUR, DAY, 3 * DAY, 7 * DAY, 90 * DAY] {
            let ticks = time_ticks(Range::Last(length).window(end));
            assert!((1..=8).contains(&ticks.len()), "{length}: {ticks:?}");
            assert!(ticks.iter().all(|(t, _)| (end - length - 60..=end).contains(t)));
        }
        let points = [(0, 1.), (60, 1.), (150, 1.), (300, 1.)];
        assert_eq!(parts(&points, 60).map(<[_]>::len).collect::<Vec<_>>(), [3, 1]);
        assert_eq!(parts(&[], 60).count(), 0);
    }

    #[test]
    fn ranges() {
        let now = 1_700_000_000;
        let (start, end) = (now - 7200 - now % 60, now - now % 60);
        assert_eq!(read_range(&field_time(start), &field_time(end), now), Ok(Range::Between(start, end)));
        let error = |a: &str, b: &str| read_range(a, b, now).unwrap_err();
        assert_eq!(error("", ""), "Start date is required");
        assert_eq!(error("2020-01-01T00:00", " "), "End date is required");
        assert_eq!(error("yesterday", "2020-01-01T00:00"), "Start date is invalid");
        assert_eq!(error("2020-01-01T00:00", "2020-13-01T00:00"), "End date is invalid");
        assert_eq!(error("2020-01-01T00:00", "2020-01-01T00:00"), "Start date must be before end date");
        assert_eq!(error("2020-01-01T00:00", "2090-01-01T00:00"), "End date cannot be in the future");
        assert_eq!(range_title(Range::Last(HOUR)), "1 hour");
    }
}
