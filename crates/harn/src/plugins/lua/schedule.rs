//! Next fire time for a Lua schedule.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use harn_lua::Schedule;

use crate::plugins::dispatcher::{next_rrule_millis, now_ms};

/// `true` when `rate_secs` has elapsed since `last`.
pub(super) fn rate_open(last: Option<SystemTime>, rate_secs: u64, now: SystemTime) -> bool {
    let Some(last) = last else {
        return true;
    };
    now.duration_since(last).unwrap_or_default() >= Duration::from_secs(rate_secs)
}

/// First time a schedule may run. An interval waits one gap.
pub(super) fn initial_due(schedule: &Schedule, now: SystemTime) -> Option<SystemTime> {
    match schedule {
        Schedule::Interval { every_ms } => Some(now + Duration::from_millis(*every_ms)),
        Schedule::Daily { hour, minute } => Some(next_daily(*hour, *minute, now)),
        Schedule::RRule { rule, timezone } => {
            let start = now_ms();
            next_rrule_millis(start, rule, timezone, start).map(time_from_millis)
        }
    }
}

/// The run after `fired`.
pub(super) fn following(
    schedule: &Schedule,
    start: SystemTime,
    fired: SystemTime,
) -> Option<SystemTime> {
    match schedule {
        Schedule::Interval { every_ms } => Some(fired + Duration::from_millis(*every_ms)),
        Schedule::Daily { hour, minute } => {
            Some(next_daily(*hour, *minute, fired + Duration::from_secs(1)))
        }
        Schedule::RRule { rule, timezone } => {
            let start_ms = millis(start);
            let after_ms = millis(fired);
            next_rrule_millis(start_ms, rule, timezone, after_ms).map(time_from_millis)
        }
    }
}

fn next_daily(hour: u32, minute: u32, now: SystemTime) -> SystemTime {
    let secs = millis(now) / 1_000;
    let day = secs / 86_400;
    let mut target = day * 86_400 + u64::from(hour) * 3_600 + u64::from(minute) * 60;
    if target <= secs {
        target += 86_400;
    }
    UNIX_EPOCH + Duration::from_secs(target)
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn time_from_millis(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_blocks_a_second_fire_inside_the_window() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert!(rate_open(None, 60, now));
        assert!(!rate_open(Some(now), 60, now + Duration::from_secs(30)));
        assert!(rate_open(Some(now), 60, now + Duration::from_secs(60)));
    }

    #[test]
    fn daily_schedule_moves_to_the_next_utc_clock_time() {
        let now = UNIX_EPOCH + Duration::from_secs(8 * 3_600 + 30 * 60);
        let due = initial_due(&Schedule::Daily { hour: 8, minute: 0 }, now)
            .unwrap_or_else(|| panic!("missing due"));
        let expected = UNIX_EPOCH + Duration::from_secs(86_400 + 8 * 3_600);
        assert_eq!(due, expected);
    }
}
