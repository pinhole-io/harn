import { ClientError, isAbort } from './errors'

/** How many times to reopen the event stream after the server drops. */
export const EVENT_STREAM_RECONNECT_ATTEMPTS = 40
/** Pause between reopen attempts. */
export const EVENT_STREAM_RECONNECT_DELAY_MS = 250

export type Sleep = (ms: number, signal: AbortSignal) => Promise<void>

/** Wait, and stop early when `signal` aborts. */
export function reconnectDelay(
  ms: number,
  signal: AbortSignal,
  sleep: Sleep = defaultSleep,
): Promise<void> {
  return sleep(ms, signal)
}

/**
 * Open an event stream, retrying while the server is unavailable.
 *
 * Throws `AbortError` when cancelled. Throws `server unavailable` when the
 * attempt budget is spent. Other errors fail immediately.
 */
export async function openEventStreamWithRetry<T>(
  open: () => Promise<T>,
  signal: AbortSignal,
  options?: {
    maxAttempts?: number
    delayMs?: number
    sleep?: Sleep
  },
): Promise<T> {
  const maxAttempts = options?.maxAttempts ?? EVENT_STREAM_RECONNECT_ATTEMPTS
  const delayMs = options?.delayMs ?? EVENT_STREAM_RECONNECT_DELAY_MS
  const sleep = options?.sleep ?? defaultSleep
  if (maxAttempts < 1) throw new ClientError('server unavailable')
  let lastError: unknown
  for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
    if (signal.aborted) throw new DOMException('aborted', 'AbortError')
    try {
      return await open()
    } catch (err) {
      if (isAbort(err)) throw err
      lastError = err
      if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
      if (attempt === maxAttempts) break
      await sleep(delayMs, signal)
    }
  }
  if (signal.aborted) throw new DOMException('aborted', 'AbortError')
  throw lastError instanceof ClientError ? lastError : new ClientError('server unavailable')
}

function defaultSleep(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    const timer = setTimeout(done, ms)
    signal.addEventListener('abort', done, { once: true })

    function done(): void {
      clearTimeout(timer)
      signal.removeEventListener('abort', done)
      resolve()
    }
  })
}
