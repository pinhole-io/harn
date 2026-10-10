import { expect, test } from 'bun:test'

import { ClientError } from './errors'
import {
  EVENT_STREAM_RECONNECT_ATTEMPTS,
  openEventStreamWithRetry,
  reconnectDelay,
} from './reconnect'

test('reconnect succeeds after transient server unavailable errors', async () => {
  let attempts = 0
  const stream = await openEventStreamWithRetry(
    async () => {
      attempts += 1
      if (attempts < 3) throw new ClientError('server unavailable')
      return { id: attempts }
    },
    new AbortController().signal,
    {
      maxAttempts: 5,
      delayMs: 0,
      sleep: async () => undefined,
    },
  )
  expect(stream).toEqual({ id: 3 })
  expect(attempts).toBe(3)
})

test('reconnect stops after the attempt budget', async () => {
  let attempts = 0
  await expect(
    openEventStreamWithRetry(
      async () => {
        attempts += 1
        throw new ClientError('server unavailable')
      },
      new AbortController().signal,
      {
        maxAttempts: 4,
        delayMs: 0,
        sleep: async () => undefined,
      },
    ),
  ).rejects.toMatchObject({ message: 'server unavailable' })
  expect(attempts).toBe(4)
})

test('reconnect fails immediately on a non-connection error', async () => {
  let attempts = 0
  await expect(
    openEventStreamWithRetry(
      async () => {
        attempts += 1
        throw new ClientError('invalid event')
      },
      new AbortController().signal,
      {
        maxAttempts: 5,
        delayMs: 0,
        sleep: async () => undefined,
      },
    ),
  ).rejects.toMatchObject({ message: 'invalid event' })
  expect(attempts).toBe(1)
})

test('reconnect aborts between attempts', async () => {
  const stop = new AbortController()
  let attempts = 0
  await expect(
    openEventStreamWithRetry(
      async () => {
        attempts += 1
        stop.abort()
        throw new ClientError('server unavailable')
      },
      stop.signal,
      {
        maxAttempts: EVENT_STREAM_RECONNECT_ATTEMPTS,
        delayMs: 1,
        sleep: reconnectDelay,
      },
    ),
  ).rejects.toMatchObject({ name: 'AbortError' })
  expect(attempts).toBe(1)
})
