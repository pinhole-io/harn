use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rrule::{RRule, RRuleSet, Unvalidated};
use serde::{Deserialize, Serialize};

pub(super) const MAX_JOBS: usize = 1_024;
pub(super) const MAX_PROMPT_BYTES: usize = 16 * 1_024;
const MAX_NAME_BYTES: usize = 128;
const MAX_RULE_BYTES: usize = 4 * 1_024;
const MIN_RECURRENCE_MS: u64 = 60_000;
const MAX_RRULE_COUNT: u32 = 10_000;
const MAX_RRULE_SPAN_MS: i64 = 10 * 366 * 24 * 60 * 60 * 1_000;
pub(super) const MAX_DELAY_MS: u64 = MAX_RRULE_SPAN_MS.unsigned_abs();

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DispatchRequest {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) prompt: String,
    pub(crate) wake_at_ms: Option<u64>,
    /// Start after this delay from creation. Excludes [`Self::wake_at_ms`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) delay_ms: Option<u64>,
    pub(crate) interval_ms: Option<u64>,
    pub(crate) rrule: Option<String>,
    pub(crate) timezone: Option<String>,
    /// Maximum interval runs. An interval needs this or [`Self::until_ms`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) max_runs: Option<u32>,
    /// Last allowed interval start, in milliseconds. An interval needs this or [`Self::max_runs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) until_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JobStatus {
    Scheduled,
    Running,
    Paused,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Recurrence {
    OneShot {
        at_ms: u64,
    },
    Interval {
        start_ms: u64,
        interval_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_runs: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_ms: Option<u64>,
    },
    RRule {
        start_ms: u64,
        rule: String,
        timezone: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct DispatchJob {
    pub(super) request: DispatchRequest,
    pub(super) recurrence: Recurrence,
    pub(super) status: JobStatus,
    pub(super) next_run_at_ms: Option<u64>,
    pub(super) last_started_at_ms: Option<u64>,
    pub(super) last_conversation_id: Option<String>,
    pub(super) last_error: Option<String>,
    pub(super) created_at_ms: u64,
    pub(super) updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct JobView {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) status: JobStatus,
    pub(crate) schedule: ScheduleView,
    pub(crate) next_run_at_ms: Option<u64>,
    pub(crate) last_started_at_ms: Option<u64>,
    pub(crate) last_conversation_id: Option<String>,
    pub(crate) last_error: Option<String>,
    pub(crate) created_at_ms: u64,
    pub(crate) updated_at_ms: u64,
    /// Reply from a one-shot that started now. Absent on a schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ScheduleView {
    OneShot {
        at_ms: u64,
    },
    Interval {
        start_ms: u64,
        interval_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_runs: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_ms: Option<u64>,
    },
    RRule {
        start_ms: u64,
        rule: String,
        timezone: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DispatchError {
    InvalidId,
    InvalidName,
    InvalidPrompt,
    InvalidSchedule,
    PastWake,
    InvalidTimezone,
    InvalidRRule,
    UnboundedRRule,
    UnboundedInterval,
    RecurrenceTooFrequent,
    Conflict,
    NotFound,
    InvalidState,
    Capacity,
    Store,
    Unavailable,
}

impl DispatchError {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::InvalidId => "invalid dispatch id",
            Self::InvalidName => "invalid dispatch name",
            Self::InvalidPrompt => "invalid dispatch prompt",
            Self::InvalidSchedule => "invalid dispatch schedule",
            Self::PastWake => "wake_at must be in the future",
            Self::InvalidTimezone => "invalid dispatch timezone",
            Self::InvalidRRule => "invalid recurrence rule",
            Self::UnboundedRRule => "recurrence rule must have COUNT or UNTIL",
            Self::UnboundedInterval => "interval schedule must have a run count or until",
            Self::RecurrenceTooFrequent => "recurrence must be at least 60 seconds apart",
            Self::Conflict => "dispatch id already exists with different input",
            Self::NotFound => "schedule not found",
            Self::InvalidState => "schedule state does not allow this operation",
            Self::Capacity => "too many schedules",
            Self::Store => "schedule store unavailable",
            Self::Unavailable => "dispatcher unavailable",
        }
    }
}

impl DispatchRequest {
    pub(super) fn validate(mut self, now_ms: u64) -> Result<DispatchJob, DispatchError> {
        if !valid_id(&self.id) {
            return Err(DispatchError::InvalidId);
        }
        if self.name.as_deref().is_some_and(|name| !valid_name(name)) {
            return Err(DispatchError::InvalidName);
        }
        if self.prompt.is_empty()
            || self.prompt.len() > MAX_PROMPT_BYTES
            || self.prompt.contains('\0')
        {
            return Err(DispatchError::InvalidPrompt);
        }
        if self.interval_ms.is_some() && self.rrule.is_some() {
            return Err(DispatchError::InvalidSchedule);
        }
        let start_ms = match (self.wake_at_ms, self.delay_ms) {
            (Some(_), Some(_)) => return Err(DispatchError::InvalidSchedule),
            (Some(at_ms), None) => at_ms,
            (None, Some(delay_ms)) => {
                if delay_ms == 0 || delay_ms > MAX_DELAY_MS {
                    return Err(DispatchError::InvalidSchedule);
                }
                now_ms
                    .checked_add(delay_ms)
                    .ok_or(DispatchError::InvalidSchedule)?
            }
            (None, None) => now_ms,
        };
        validate_timestamp(start_ms)?;
        let recurrence = if let Some(interval_ms) = self.interval_ms {
            if interval_ms < MIN_RECURRENCE_MS {
                return Err(DispatchError::RecurrenceTooFrequent);
            }
            if self.timezone.is_some() {
                return Err(DispatchError::InvalidSchedule);
            }
            let max_runs = self.max_runs;
            let until_ms = self.until_ms;
            if max_runs.is_none() && until_ms.is_none() {
                return Err(DispatchError::UnboundedInterval);
            }
            if max_runs.is_some_and(|count| count == 0 || count > MAX_RRULE_COUNT) {
                return Err(DispatchError::InvalidSchedule);
            }
            if let Some(until_ms) = until_ms {
                validate_timestamp(until_ms)?;
                if until_ms < start_ms
                    || until_ms.saturating_sub(start_ms)
                        > u64::try_from(MAX_RRULE_SPAN_MS).unwrap_or(u64::MAX)
                {
                    return Err(DispatchError::InvalidSchedule);
                }
            }
            Recurrence::Interval {
                start_ms,
                interval_ms,
                max_runs,
                until_ms,
            }
        } else if let Some(rule) = self.rrule.take() {
            if self.max_runs.is_some() || self.until_ms.is_some() {
                return Err(DispatchError::InvalidSchedule);
            }
            let timezone = self.timezone.take().unwrap_or_else(|| "UTC".to_string());
            let normalized_start = start_ms / 1_000 * 1_000;
            let normalized_rule = validate_rrule(normalized_start, &rule, &timezone)?;
            self.rrule = Some(normalized_rule.clone());
            self.timezone = Some(timezone.clone());
            Recurrence::RRule {
                start_ms: normalized_start,
                rule: normalized_rule,
                timezone,
            }
        } else {
            if self.timezone.is_some() || self.max_runs.is_some() || self.until_ms.is_some() {
                return Err(DispatchError::InvalidSchedule);
            }
            Recurrence::OneShot { at_ms: start_ms }
        };
        let next_run_at_ms = Some(match &recurrence {
            Recurrence::RRule { start_ms, .. } => *start_ms,
            _ => start_ms,
        });
        Ok(DispatchJob {
            request: self,
            recurrence,
            status: JobStatus::Scheduled,
            next_run_at_ms,
            last_started_at_ms: None,
            last_conversation_id: None,
            last_error: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }
}

impl DispatchJob {
    pub(super) fn view(&self) -> JobView {
        JobView {
            id: self.request.id.clone(),
            name: self.request.name.clone(),
            status: self.status,
            schedule: match &self.recurrence {
                Recurrence::OneShot { at_ms } => ScheduleView::OneShot { at_ms: *at_ms },
                Recurrence::Interval {
                    start_ms,
                    interval_ms,
                    max_runs,
                    until_ms,
                } => ScheduleView::Interval {
                    start_ms: *start_ms,
                    interval_ms: *interval_ms,
                    max_runs: *max_runs,
                    until_ms: *until_ms,
                },
                Recurrence::RRule {
                    start_ms,
                    rule,
                    timezone,
                } => ScheduleView::RRule {
                    start_ms: *start_ms,
                    rule: rule.clone(),
                    timezone: timezone.clone(),
                },
            },
            next_run_at_ms: self.next_run_at_ms,
            last_started_at_ms: self.last_started_at_ms,
            last_conversation_id: self.last_conversation_id.clone(),
            last_error: self.last_error.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            reply: None,
        }
    }

    pub(super) fn next_after(&self, after_ms: u64) -> Result<Option<u64>, DispatchError> {
        match &self.recurrence {
            Recurrence::OneShot { .. } => Ok(None),
            Recurrence::Interval {
                start_ms,
                interval_ms,
                max_runs,
                until_ms,
            } => {
                let elapsed = after_ms.saturating_sub(*start_ms);
                let steps = elapsed / *interval_ms + 1;
                if max_runs.is_some_and(|count| steps >= u64::from(count)) {
                    return Ok(None);
                }
                let next = start_ms.checked_add(
                    interval_ms
                        .checked_mul(steps)
                        .ok_or(DispatchError::InvalidSchedule)?,
                );
                if until_ms.is_some_and(|until| next.is_some_and(|next| next > until)) {
                    return Ok(None);
                }
                if let Some(next) = next {
                    validate_timestamp(next)?;
                }
                Ok(next)
            }
            Recurrence::RRule {
                start_ms,
                rule,
                timezone,
            } => next_rrule_after(*start_ms, rule, timezone, after_ms),
        }
    }

    pub(super) fn recover(&mut self, now_ms: u64) -> Result<bool, DispatchError> {
        if self.status != JobStatus::Running {
            return Ok(false);
        }
        self.updated_at_ms = now_ms;
        match &self.recurrence {
            Recurrence::OneShot { .. } => {
                self.status = JobStatus::Failed;
                self.last_error = Some("dispatch interrupted by server restart".to_string());
            }
            _ => {
                self.status = JobStatus::Scheduled;
                self.next_run_at_ms = self.next_after(now_ms)?;
            }
        }
        Ok(true)
    }

    pub(super) fn valid_stored(&self) -> bool {
        let Ok(validated) = self.request.clone().validate(self.created_at_ms) else {
            return false;
        };
        if validated.recurrence != self.recurrence
            || self.updated_at_ms < self.created_at_ms
            || self
                .last_conversation_id
                .as_deref()
                .is_some_and(|id| !crate::turns::valid_conversation_id(id))
            || self
                .last_error
                .as_deref()
                .is_some_and(|error| error.len() > 512 || error.chars().any(char::is_control))
        {
            return false;
        }
        match self.status {
            JobStatus::Scheduled | JobStatus::Paused => self.next_run_at_ms.is_some(),
            JobStatus::Running => true,
            JobStatus::Completed | JobStatus::Failed => self.next_run_at_ms.is_none(),
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(super) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_NAME_BYTES
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn validate_rrule(start_ms: u64, input: &str, timezone: &str) -> Result<String, DispatchError> {
    if input.is_empty() || input.len() > MAX_RULE_BYTES || input.contains(['\r', '\n', '\0']) {
        return Err(DispatchError::InvalidRRule);
    }
    let rule_text = input.strip_prefix("RRULE:").unwrap_or(input);
    let rule =
        RRule::<Unvalidated>::from_str(rule_text).map_err(|_| DispatchError::InvalidRRule)?;
    let start_set = rrule_set_at(start_ms, timezone)?;
    let start = *start_set.get_dt_start();
    let validated = rule
        .validate(start)
        .map_err(|_| DispatchError::InvalidRRule)?;
    let count = validated.get_count();
    let until = validated.get_until();
    if count.is_none() && until.is_none() {
        return Err(DispatchError::UnboundedRRule);
    }
    if count == Some(0)
        || (count.is_some() && until.is_some())
        || count.is_some_and(|count| count > MAX_RRULE_COUNT)
        || until.is_some_and(|until| {
            let span = until.timestamp_millis() - start.timestamp_millis();
            !(0..=MAX_RRULE_SPAN_MS).contains(&span)
        })
    {
        return Err(DispatchError::InvalidRRule);
    }
    let normalized = validated.to_string();
    if let Some(next_ms) = next_rrule_after(start_ms, &normalized, timezone, start_ms)?
        && next_ms.saturating_sub(start_ms) < MIN_RECURRENCE_MS
    {
        return Err(DispatchError::RecurrenceTooFrequent);
    }
    Ok(normalized)
}

pub(crate) fn next_rrule_millis(
    start_ms: u64,
    rule: &str,
    timezone: &str,
    after_ms: u64,
) -> Option<u64> {
    next_rrule_after(start_ms, rule, timezone, after_ms).unwrap_or_default()
}

fn next_rrule_after(
    start_ms: u64,
    rule: &str,
    timezone: &str,
    after_ms: u64,
) -> Result<Option<u64>, DispatchError> {
    let start_set = rrule_set_at(start_ms, timezone)?;
    let after_set = rrule_set_at(after_ms.saturating_add(1_000), timezone)?;
    let start = *start_set.get_dt_start();
    let after = *after_set.get_dt_start();
    let parsed = RRule::<Unvalidated>::from_str(rule).map_err(|_| DispatchError::InvalidRRule)?;
    let validated = parsed
        .validate(start)
        .map_err(|_| DispatchError::InvalidRRule)?;
    let dates = RRuleSet::new(start)
        .rrule(validated)
        .after(after)
        .all(1)
        .dates;
    dates
        .first()
        .map(|date| {
            u64::try_from(date.timestamp_millis()).map_err(|_| DispatchError::InvalidSchedule)
        })
        .transpose()
}

fn rrule_set_at(timestamp_ms: u64, timezone: &str) -> Result<RRuleSet, DispatchError> {
    if timezone.is_empty()
        || timezone.len() > 128
        || !timezone
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'+'))
    {
        return Err(DispatchError::InvalidTimezone);
    }
    let timestamp_ms = i64::try_from(timestamp_ms).map_err(|_| DispatchError::InvalidSchedule)?;
    let timestamp = jiff::Timestamp::from_millisecond(timestamp_ms)
        .map_err(|_| DispatchError::InvalidSchedule)?;
    let utc_start = timestamp.strftime("%Y%m%dT%H%M%SZ").to_string();
    let utc_set = RRuleSet::from_str(&format!("DTSTART:{utc_start}\nRRULE:FREQ=DAILY;COUNT=1"))
        .map_err(|_| DispatchError::InvalidSchedule)?;
    let timezone_set = RRuleSet::from_str(&format!(
        "DTSTART;TZID={timezone}:19700101T000000\nRRULE:FREQ=DAILY;COUNT=1"
    ))
    .map_err(|_| DispatchError::InvalidTimezone)?;
    Ok(RRuleSet::new(
        utc_set
            .get_dt_start()
            .with_timezone(&timezone_set.get_dt_start().timezone()),
    ))
}

fn validate_timestamp(timestamp_ms: u64) -> Result<(), DispatchError> {
    let timestamp_ms = i64::try_from(timestamp_ms).map_err(|_| DispatchError::InvalidSchedule)?;
    jiff::Timestamp::from_millisecond(timestamp_ms)
        .map(|_| ())
        .map_err(|_| DispatchError::InvalidSchedule)
}
