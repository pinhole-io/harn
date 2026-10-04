export type ScheduleAction = 'pause' | 'resume' | 'cancel'
export type ScheduleStatus = 'scheduled' | 'running' | 'paused' | 'completed' | 'failed'

export type ScheduleSpec =
  | { kind: 'one_shot'; atMs: number }
  | { kind: 'interval'; startMs: number; intervalMs: number }
  | { kind: 'rrule'; startMs: number; rule: string; timezone: string }

export interface DispatchSchedule {
  id: string
  name: string | null
  status: ScheduleStatus
  schedule: ScheduleSpec
  nextRunAtMs: number | null
  lastStartedAtMs: number | null
  lastConversationId: string | null
  lastError: string | null
}

const statuses = new Set<ScheduleStatus>(['scheduled', 'running', 'paused', 'completed', 'failed'])

export function parseScheduleList(value: unknown): DispatchSchedule[] | null {
  const record = asRecord(value)
  if (!record || !Array.isArray(record.schedules) || record.schedules.length > 1024) return null
  const schedules: DispatchSchedule[] = []
  for (const item of record.schedules) {
    const schedule = parseSchedule(item)
    if (!schedule) return null
    schedules.push(schedule)
  }
  return schedules
}

export function parseSchedule(value: unknown): DispatchSchedule | null {
  const record = asRecord(value)
  if (!record) return null
  const id = boundedString(record.id, 128)
  const name = nullableString(record.name, 128)
  const status = typeof record.status === 'string' ? record.status : ''
  const schedule = parseSpec(record.schedule)
  const nextRunAtMs = nullableTimestamp(record.next_run_at_ms)
  const lastStartedAtMs = nullableTimestamp(record.last_started_at_ms)
  const lastConversationId = nullableString(record.last_conversation_id, 128)
  const lastError = nullableString(record.last_error, 512)
  if (
    id === null ||
    name === undefined ||
    !statuses.has(status as ScheduleStatus) ||
    !schedule ||
    nextRunAtMs === undefined ||
    lastStartedAtMs === undefined ||
    lastConversationId === undefined ||
    lastError === undefined
  ) {
    return null
  }
  return {
    id,
    name,
    status: status as ScheduleStatus,
    schedule,
    nextRunAtMs,
    lastStartedAtMs,
    lastConversationId,
    lastError,
  }
}

export function scheduleActions(schedule: DispatchSchedule): ScheduleAction[] {
  if (schedule.status === 'scheduled') return ['pause', 'cancel']
  if (schedule.status === 'paused') return ['resume', 'cancel']
  return ['cancel']
}

export function scheduleActionLabel(action: ScheduleAction): string {
  if (action === 'pause') return 'Pause'
  if (action === 'resume') return 'Resume'
  return 'Cancel'
}

export function scheduleDetail(schedule: DispatchSchedule): string {
  if (schedule.status === 'scheduled' && schedule.nextRunAtMs !== null) {
    return `scheduled · ${formatTimestamp(schedule.nextRunAtMs)}`
  }
  return schedule.status
}

function parseSpec(value: unknown): ScheduleSpec | null {
  const record = asRecord(value)
  if (!record || typeof record.kind !== 'string') return null
  if (record.kind === 'one_shot') {
    const atMs = timestamp(record.at_ms)
    return atMs === null ? null : { kind: 'one_shot', atMs }
  }
  if (record.kind === 'interval') {
    const startMs = timestamp(record.start_ms)
    const intervalMs = positiveInteger(record.interval_ms)
    return startMs === null || intervalMs === null
      ? null
      : { kind: 'interval', startMs, intervalMs }
  }
  if (record.kind === 'rrule') {
    const startMs = timestamp(record.start_ms)
    const rule = boundedString(record.rule, 4096)
    const timezone = boundedString(record.timezone, 128)
    return startMs === null || rule === null || timezone === null
      ? null
      : { kind: 'rrule', startMs, rule, timezone }
  }
  return null
}

function formatTimestamp(value: number): string {
  return new Date(value).toISOString().replace('T', ' ').slice(0, 16)
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function boundedString(value: unknown, maxBytes: number): string | null {
  if (
    typeof value !== 'string' ||
    value.length === 0 ||
    new TextEncoder().encode(value).byteLength > maxBytes ||
    /[\u0000-\u001f\u007f]/.test(value)
  ) {
    return null
  }
  return value
}

function nullableString(value: unknown, maxBytes: number): string | null | undefined {
  if (value === null) return null
  return boundedString(value, maxBytes) ?? undefined
}

function nullableTimestamp(value: unknown): number | null | undefined {
  if (value === null) return null
  return timestamp(value) ?? undefined
}

function timestamp(value: unknown): number | null {
  return positiveInteger(value, true)
}

function positiveInteger(value: unknown, allowZero = false): number | null {
  if (
    typeof value !== 'number' ||
    !Number.isSafeInteger(value) ||
    (allowZero ? value < 0 : value <= 0) ||
    !Number.isFinite(new Date(value).getTime())
  ) {
    return null
  }
  return value
}
