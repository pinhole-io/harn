import { expect, test } from 'bun:test'

import { parseScheduleList, scheduleActions, scheduleDetail } from './schedules'

const scheduled = {
  id: 'daily-review',
  name: 'Daily review',
  status: 'scheduled',
  schedule: {
    kind: 'rrule',
    start_ms: 1_760_000_000_000,
    rule: 'FREQ=DAILY;COUNT=3',
    timezone: 'America/Los_Angeles',
  },
  next_run_at_ms: 1_760_000_000_000,
  last_started_at_ms: null,
  last_conversation_id: null,
  last_error: null,
}

test('schedule responses are validated and normalized', () => {
  const schedules = parseScheduleList({ schedules: [scheduled] })
  expect(schedules).toHaveLength(1)
  expect(schedules?.[0]).toEqual({
    id: 'daily-review',
    name: 'Daily review',
    status: 'scheduled',
    schedule: {
      kind: 'rrule',
      startMs: 1_760_000_000_000,
      rule: 'FREQ=DAILY;COUNT=3',
      timezone: 'America/Los_Angeles',
    },
    nextRunAtMs: 1_760_000_000_000,
    lastStartedAtMs: null,
    lastConversationId: null,
    lastError: null,
  })
  expect(scheduleActions(schedules?.[0] as NonNullable<typeof schedules>[number])).toEqual([
    'pause',
    'cancel',
  ])
  expect(scheduleDetail(schedules?.[0] as NonNullable<typeof schedules>[number])).toContain(
    'scheduled',
  )
})

test('schedule controls follow the current state', () => {
  const schedules = parseScheduleList({
    schedules: [
      { ...scheduled, id: 'paused', status: 'paused' },
      { ...scheduled, id: 'running', status: 'running' },
    ],
  })
  expect(schedules).not.toBeNull()
  expect(scheduleActions(schedules?.[0] as NonNullable<typeof schedules>[number])).toEqual([
    'resume',
    'cancel',
  ])
  expect(scheduleActions(schedules?.[1] as NonNullable<typeof schedules>[number])).toEqual([
    'cancel',
  ])
})

test('malformed schedule responses are rejected', () => {
  expect(parseScheduleList({ schedules: [{ ...scheduled, id: 'bad\nid' }] })).toBeNull()
  expect(parseScheduleList({ schedules: [{ ...scheduled, status: 'unknown' }] })).toBeNull()
  expect(parseScheduleList({ schedules: 'not-an-array' })).toBeNull()
})
