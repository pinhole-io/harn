use super::*;

impl DispatchJob {
    pub(in super::super) fn view(&self) -> JobView {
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

    pub(in super::super) fn next_after(&self, after_ms: u64) -> Result<Option<u64>, DispatchError> {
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

    pub(in super::super) fn recover(&mut self, now_ms: u64) -> Result<bool, DispatchError> {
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

    pub(in super::super) fn valid_stored(&self) -> bool {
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

pub(in super::super) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}

pub(super) fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_NAME_BYTES
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

pub(super) fn validate_rrule(
    start_ms: u64,
    input: &str,
    timezone: &str,
) -> Result<String, DispatchError> {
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

pub(super) fn next_rrule_after(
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

pub(super) fn rrule_set_at(timestamp_ms: u64, timezone: &str) -> Result<RRuleSet, DispatchError> {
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

pub(super) fn validate_timestamp(timestamp_ms: u64) -> Result<(), DispatchError> {
    let timestamp_ms = i64::try_from(timestamp_ms).map_err(|_| DispatchError::InvalidSchedule)?;
    jiff::Timestamp::from_millisecond(timestamp_ms)
        .map(|_| ())
        .map_err(|_| DispatchError::InvalidSchedule)
}
