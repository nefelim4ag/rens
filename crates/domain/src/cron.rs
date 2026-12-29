//! The schedule of a `CronJob` in words.

/// The values from the first to the last one, with a step. `is_star` when the text has `*` instead of values.
#[derive(Clone, Copy)]
struct Part {
    from: u32,
    to: u32,
    step: u32,
    is_star: bool,
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

fn parse(text: &str, min: u32, max: u32, names: &[&str]) -> Option<Vec<Part>> {
    let value = |text: &str| -> Option<u32> {
        let number = match text.parse::<u32>() {
            Ok(number) => number,
            Err(_) => {
                let short = |n: &&str| n.get(..3).is_some_and(|n| n.eq_ignore_ascii_case(text));
                u32::try_from(names.iter().position(short)?).ok()? + min
            }
        };
        (min..=max).contains(&number).then_some(number)
    };
    let part = |text: &str| -> Option<Part> {
        let (base, step) = text.split_once('/').map_or(Some((text, None)), |(base, step)| Some((base, Some(step.parse().ok().filter(|s| *s > 0)?))))?;
        let is_star = base == "*" || base == "?";
        let (from, to) = match base.split_once('-') {
            _ if is_star => (min, max),
            Some((from, to)) => (value(from)?, value(to)?),
            // `5/10` goes from 5 to the end.
            None => (value(base)?, if step.is_some() { max } else { value(base)? }),
        };
        (from <= to).then_some(Part { from, to, step: step.unwrap_or(1), is_star })
    };
    text.split(',').map(part).collect()
}

/// `a, b and c`
fn join(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

fn clock(hour: u32, minute: u32) -> String {
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{:02}:{minute:02} {half}", (hour + 11) % 12 + 1)
}

/// `None` when the field allows every value.
fn phrase(parts: &[Part], unit: &str, name: impl Fn(u32) -> String) -> Option<String> {
    if parts.iter().any(|p| p.is_star && p.step == 1) {
        return None;
    }
    let one = |p: &Part| {
        let range = format!("{} through {}", name(p.from), name(p.to));
        match (p.from == p.to, p.step) {
            (true, _) => name(p.from),
            (_, 1) => range,
            (_, step) if p.is_star => format!("every {step} {unit}s"),
            (_, step) => format!("every {step} {unit}s from {range}"),
        }
    };
    Some(join(&parts.iter().map(one).collect::<Vec<_>>()))
}

fn words(schedule: &str) -> Option<String> {
    let fields: Vec<_> = schedule.split_whitespace().collect();
    let [minute, hour, day, month, week] = fields.as_slice() else { return None };
    let (minutes, hours) = (parse(minute, 0, 59, &[])?, parse(hour, 0, 23, &[])?);
    let single = |parts: &[Part]| parts.iter().all(|p| p.from == p.to);
    let mut out = Vec::new();
    match minutes.as_slice() {
        [minute] if single(&minutes) && single(&hours) => out.push(format!("at {}", join(&hours.iter().map(|h| clock(h.from, minute.from)).collect::<Vec<_>>()))),
        _ => {
            let on_the_hour = *minute == "0";
            if !on_the_hour {
                out.push(match phrase(&minutes, "minute", |m| m.to_string()) {
                    None => "every minute".into(),
                    Some(text) if text.starts_with("every") => text,
                    Some(text) => format!("at minute {text} past the hour"),
                });
            }
            // The last hour runs to its last minute, unless the job starts only on the hour.
            let end = |hour| clock(hour, if on_the_hour { 0 } else { 59 });
            for h in &hours {
                let every = if h.step == 1 { "every hour".to_owned() } else { format!("every {} hours", h.step) };
                let between = format!("between {} and {}", clock(h.from, 0), end(h.to));
                out.push(match (h.is_star, h.from == h.to && on_the_hour) {
                    (true, _) => every,
                    (_, true) => format!("at {}", clock(h.from, 0)),
                    _ if h.step == 1 && !on_the_hour => between,
                    _ => format!("{every}, {between}"),
                });
            }
        }
    }
    let day = phrase(&parse(day, 1, 31, &[])?, "day", |d| d.to_string()).map(|t| if t.starts_with("every") { t } else { format!("on day {t} of the month") });
    // 7 is Sunday too.
    let week = phrase(&parse(week, 0, 7, &DAYS)?, "day", |d| DAYS.get(d as usize % 7).map(|d| (*d).to_owned()).unwrap_or_default());
    let week = week.map(|t| if t.starts_with("every") { format!("{t} of the week") } else { format!("on {t}") });
    out.push(match (day, week) {
        (None, None) => "every day".into(),
        // Kubernetes starts the job when one of the two fields matches.
        (Some(day), Some(week)) => format!("{day} or {week}"),
        (day, week) => day.or(week)?,
    });
    out.extend(phrase(&parse(month, 1, 12, &MONTHS)?, "month", |m| MONTHS.get(m as usize - 1).map(|m| (*m).to_owned()).unwrap_or_default()).map(|t| if t.starts_with("every") { t } else { format!("in {t}") }));
    let text = out.join(", ");
    Some(text.get(..1)?.to_uppercase() + text.get(1..)?)
}

/// The text for a schedule with single spaces.
pub fn describe(schedule: &str) -> String {
    let plain = match schedule {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        other => match other.strip_prefix("@every ") {
            Some(time) => return format!("Every {time}"),
            None => other,
        },
    };
    words(plain).unwrap_or_else(|| "Unrecognized cron expression syntax".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn schedules_in_words() {
        for (schedule, text) in [
            ("* * * * *", "Every minute, every hour, every day"),
            ("*/5 * * * *", "Every 5 minutes, every hour, every day"),
            ("@hourly", "Every hour, every day"),
            ("0 */2 * * *", "Every 2 hours, every day"),
            ("30 14 * * *", "At 02:30 PM, every day"),
            ("0 0,6,12 * * mon-fri", "At 12:00 AM, 06:00 AM and 12:00 PM, on Monday through Friday"),
            ("*/10 9-17 * * *", "Every 10 minutes, between 09:00 AM and 05:59 PM, every day"),
            ("0 9-17/2 * * *", "Every 2 hours, between 09:00 AM and 05:00 PM, every day"),
            ("5,10 * 1 1 *", "At minute 5 and 10 past the hour, every hour, on day 1 of the month, in January"),
            ("0 0 1,15 */3 7", "At 12:00 AM, on day 1 and 15 of the month or on Sunday, every 3 months"),
            ("@every 1h30m", "Every 1h30m"),
        ] {
            assert_eq!(super::describe(schedule), text, "{schedule}");
        }
        for wrong in ["", "* * * *", "60 * * * *", "5-1 * * * *", "*/0 * * * *", "a * * * *", "* * 0 * *", "* * * 13 *", "1,,2 * * * *", "* * * * * *", "é * * * *"] {
            assert_eq!(super::describe(wrong), "Unrecognized cron expression syntax", "{wrong}");
        }
    }
}
