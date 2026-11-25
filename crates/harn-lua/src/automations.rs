//! Schedules and event handlers recorded by `harn.every` and `harn.on`.

use crate::error::LuaError;

const MAX_NAME: usize = 64;
const MAX_RULE: usize = 1024;
const MIN_INTERVAL_MS: u64 = 60_000;
const MIN_RATE_SECS: u64 = 10;
const MAX_RATE_SECS: u64 = 86_400;
const DEFAULT_RATE_SECS: u64 = 60;

/// When an automation runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    /// A clock schedule.
    Schedule(Schedule),
    /// A Harn event name.
    Event(String),
}

/// A clock schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// A fixed gap. The gap is at least 60 seconds.
    Interval {
        /// Gap in milliseconds.
        every_ms: u64,
    },
    /// Once a day at a UTC hour and minute.
    Daily {
        /// Hour from 0 through 23.
        hour: u32,
        /// Minute from 0 through 59.
        minute: u32,
    },
    /// An RFC 5545 rule with `COUNT` or `UNTIL`.
    RRule {
        /// Rule text without the `RRULE:` prefix.
        rule: String,
        /// IANA time zone name. `UTC` when the file omits it.
        timezone: String,
    },
}

/// One automation stored for Harn to fire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomationSpec {
    /// Stable name. Used in the dispatcher id `lua-<name>-<time>`.
    pub name: String,
    /// Minimum gap between fires, in seconds.
    pub rate_secs: u64,
    /// Clock or event.
    pub when: When,
}

/// Prompt recorded by `ctx:dispatch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FireReport {
    /// Prompt text. Empty when the callback did not dispatch.
    pub prompt: String,
}

/// Events `harn.on` accepts.
pub fn valid_event(name: &str) -> bool {
    matches!(name, "turn.completed" | "turn.failed" | "tool.blocked")
}

/// Parse a schedule expression.
pub fn parse_schedule(expr: &str) -> Result<Schedule, LuaError> {
    let expr = expr.trim();
    if let Some(rest) = expr.strip_prefix("every ") {
        return parse_every(rest.trim());
    }
    if let Some(rest) = expr.strip_prefix("daily ") {
        return parse_daily(rest.trim());
    }
    if expr.starts_with("FREQ=") || expr.starts_with("RRULE:") {
        return parse_rrule(expr);
    }
    Err(LuaError::Message(
        "schedule must be every, daily, or an RRULE".to_string(),
    ))
}

/// Parse a rate. `None` uses 60 seconds. The minimum is 10 seconds.
pub fn parse_rate(value: Option<&str>) -> Result<u64, LuaError> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_RATE_SECS);
    };
    let (number, scale) = if let Some(rest) = value.strip_suffix('s') {
        (rest, 1_u64)
    } else if let Some(rest) = value.strip_suffix('m') {
        (rest, 60)
    } else if let Some(rest) = value.strip_suffix('h') {
        (rest, 3_600)
    } else {
        (value, 1)
    };
    let count: u64 = number
        .trim()
        .parse()
        .map_err(|_| LuaError::Message(format!("invalid rate {value}")))?;
    let secs = count.saturating_mul(scale);
    if !(MIN_RATE_SECS..=MAX_RATE_SECS).contains(&secs) {
        return Err(LuaError::Message(
            "rate must be from 10 seconds through 1 day".to_string(),
        ));
    }
    Ok(secs)
}

/// Validate an automation name.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn parse_every(rest: &str) -> Result<Schedule, LuaError> {
    let (number, scale) = if let Some(value) = rest.strip_suffix('s') {
        (value, 1_000_u64)
    } else if let Some(value) = rest.strip_suffix('m') {
        (value, 60_000)
    } else if let Some(value) = rest.strip_suffix('h') {
        (value, 3_600_000)
    } else {
        return Err(LuaError::Message(
            "every expects a number and s, m, or h".to_string(),
        ));
    };
    let count: u64 = number
        .trim()
        .parse()
        .map_err(|_| LuaError::Message(format!("invalid interval {rest}")))?;
    if count == 0 {
        return Err(LuaError::Message("invalid interval".to_string()));
    }
    let every_ms = count.saturating_mul(scale);
    if every_ms < MIN_INTERVAL_MS {
        return Err(LuaError::Message(
            "a schedule must be at least 60 seconds apart".to_string(),
        ));
    }
    Ok(Schedule::Interval { every_ms })
}

fn parse_daily(rest: &str) -> Result<Schedule, LuaError> {
    let Some((hour, minute)) = rest.split_once(':') else {
        return Err(LuaError::Message("daily expects HH:MM".to_string()));
    };
    let hour: u32 = hour
        .parse()
        .map_err(|_| LuaError::Message("daily expects HH:MM".to_string()))?;
    let minute: u32 = minute
        .parse()
        .map_err(|_| LuaError::Message("daily expects HH:MM".to_string()))?;
    if hour > 23 || minute > 59 {
        return Err(LuaError::Message("daily expects HH:MM".to_string()));
    }
    Ok(Schedule::Daily { hour, minute })
}

fn parse_rrule(expr: &str) -> Result<Schedule, LuaError> {
    let rule = expr.strip_prefix("RRULE:").unwrap_or(expr);
    if rule.is_empty()
        || rule.len() > MAX_RULE
        || rule.contains(['\r', '\n', '\0'])
        || !rule.contains("FREQ=")
        || !(rule.contains("COUNT=") || rule.contains("UNTIL="))
    {
        return Err(LuaError::Message(
            "an RRULE needs FREQ and COUNT or UNTIL".to_string(),
        ));
    }
    Ok(Schedule::RRule {
        rule: rule.to_string(),
        timezone: "UTC".to_string(),
    })
}

/// A time zone name Harn can pass to the RRULE crate.
pub fn valid_timezone(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.contains("..")
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '/' | '+' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_and_daily_parse() {
        match parse_schedule("every 15m") {
            Ok(Schedule::Interval { every_ms }) => assert_eq!(every_ms, 15 * 60_000),
            other => panic!("interval was {other:?}"),
        }
        match parse_schedule("daily 08:00") {
            Ok(Schedule::Daily { hour, minute }) => {
                assert_eq!(hour, 8);
                assert_eq!(minute, 0);
            }
            other => panic!("daily was {other:?}"),
        }
        assert!(parse_schedule("every 10s").is_err());
        assert!(parse_schedule("FREQ=DAILY").is_err());
        match parse_schedule("FREQ=DAILY;COUNT=10") {
            Ok(Schedule::RRule { rule, .. }) => assert!(rule.contains("COUNT=10")),
            other => panic!("rrule was {other:?}"),
        }
    }

    #[test]
    fn rate_defaults_and_rejects_a_short_gap() {
        assert_eq!(parse_rate(None).ok(), Some(60));
        assert_eq!(parse_rate(Some("2m")).ok(), Some(120));
        assert!(parse_rate(Some("1s")).is_err());
    }
}
