import { authorizationHeader } from './auth'
import { DEFAULT_RESPONSE_LIMIT, REQUEST_TIMEOUT_MS } from './constants'
import { ClientError, connectionError, isAbort, statusMessage } from './errors'
import { endpoint } from './urls'

export async function request(
  baseUrl: string,
  path: string,
  init: RequestInit,
  limit = DEFAULT_RESPONSE_LIMIT,
): Promise<Uint8Array> {
  const headers = new Headers(init.headers)
  headers.set('authorization', authorizationHeader())
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS)
  const signal = combineSignals(init.signal ?? undefined, timeout)
  let response: Response
  try {
    response = await fetch(endpoint(baseUrl, path), { ...init, headers, signal })
  } catch (err) {
    if (init.signal?.aborted && isAbort(err)) throw err
    if (isTimeout(err)) throw new ClientError('request timed out')
    throw connectionError(err)
  }
  const bytes = await readLimitedBody(response, limit)
  if (!response.ok) throw new ClientError(statusMessage(response.status, bytes))
  return bytes
}

/** Read a body until `limit`. A larger body is rejected before it is kept. */
export async function readLimitedBody(response: Response, limit: number): Promise<Uint8Array> {
  const reader = response.body?.getReader()
  if (!reader) {
    const bytes = new Uint8Array(await response.arrayBuffer())
    if (bytes.byteLength > limit) throw new ClientError('response too large')
    return bytes
  }
  const chunks: Uint8Array[] = []
  let total = 0
  try {
    while (true) {
      const chunk = await reader.read()
      if (chunk.done) break
      const value = chunk.value
      if (!value || value.byteLength === 0) continue
      total += value.byteLength
      if (total > limit) throw new ClientError('response too large')
      chunks.push(value)
    }
  } catch (err) {
    await reader.cancel().catch(() => undefined)
    throw err
  }
  const out = new Uint8Array(total)
  let offset = 0
  for (const chunk of chunks) {
    out.set(chunk, offset)
    offset += chunk.byteLength
  }
  return out
}

export function combineSignals(
  outer: AbortSignal | undefined,
  timeout: AbortSignal,
): AbortSignal {
  if (!outer) return timeout
  if (typeof AbortSignal.any === 'function') return AbortSignal.any([outer, timeout])
  const merged = new AbortController()
  const abort = (): void => merged.abort()
  if (outer.aborted || timeout.aborted) {
    merged.abort()
    return merged.signal
  }
  outer.addEventListener('abort', abort, { once: true })
  timeout.addEventListener('abort', abort, { once: true })
  return merged.signal
}

function isTimeout(err: unknown): boolean {
  return (
    isAbort(err) ||
    (err instanceof DOMException && (err.name === 'TimeoutError' || err.name === 'AbortError'))
  )
}
