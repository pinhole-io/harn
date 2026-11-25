import { fromBinary } from '@bufbuild/protobuf'

import { type AgentEventEnvelope, AgentEventEnvelopeSchema } from '../gen/harn_pb'
import { authorizationHeader } from './auth'
import { EVENT_STREAM_CONTENT_TYPE, REQUEST_TIMEOUT_MS } from './constants'
import { ClientError, connectionError, isAbort, statusMessage } from './errors'
import { FrameDecoder } from './frame'
import { combineSignals, readLimitedBody } from './request'
import { endpoint, eventsPath } from './urls'

/** Match the Rust client. A silent stream is treated as a dead connection. */
const STREAM_IDLE_MS = 60_000

export class EventStream {
  private readonly reader: ReadableStreamDefaultReader<Uint8Array>
  private readonly decoder = new FrameDecoder()

  private constructor(body: ReadableStream<Uint8Array>) {
    this.reader = body.getReader()
  }

  static async open(
    baseUrl: string,
    conversationId: string,
    after: bigint,
    signal?: AbortSignal,
  ): Promise<EventStream> {
    const timeout = new AbortController()
    const timer = setTimeout(() => timeout.abort(), REQUEST_TIMEOUT_MS)
    const combined = combineSignals(signal, timeout.signal)
    let response: Response
    try {
      response = await fetch(
        `${endpoint(baseUrl, eventsPath(conversationId))}?after=${after.toString()}`,
        {
          headers: {
            accept: EVENT_STREAM_CONTENT_TYPE,
            authorization: authorizationHeader(),
          },
          signal: combined,
        },
      )
    } catch (err) {
      if (signal?.aborted && isAbort(err)) throw err
      if (timeout.signal.aborted) throw new ClientError('request timed out')
      throw connectionError(err)
    } finally {
      clearTimeout(timer)
    }
    if (!response.ok) {
      throw new ClientError(statusMessage(response.status, await readLimitedBody(response, 4096)))
    }
    if (!response.body) throw new ClientError('server unavailable')
    return new EventStream(response.body)
  }

  /** Complete frames from the next chunk. `null` means the body ended. */
  async nextBatch(): Promise<AgentEventEnvelope[] | null> {
    const read = this.reader.read()
    const settled = read.then(
      (value) => value,
      (err: unknown) => {
        throw connectionError(err)
      },
    )
    let timer: ReturnType<typeof setTimeout> | undefined
    const idle = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new ClientError('server unavailable')), STREAM_IDLE_MS)
    })
    let chunk: Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>['read']>>
    try {
      chunk = await Promise.race([settled, idle])
    } catch (err) {
      if (err instanceof ClientError && err.message === 'server unavailable') {
        await this.reader.cancel().catch(() => undefined)
        await settled.catch(() => undefined)
      }
      throw err
    } finally {
      clearTimeout(timer)
    }
    if (chunk.done) {
      try {
        this.decoder.finish()
      } catch {
        throw new ClientError('truncated frame')
      }
      return null
    }
    if (!chunk.value) return []
    let payloads: Uint8Array<ArrayBufferLike>[]
    try {
      payloads = this.decoder.push(chunk.value)
    } catch (err) {
      const message = err instanceof Error ? err.message : 'invalid event'
      throw new ClientError(message === 'frame too large' ? message : 'invalid event')
    }
    try {
      return payloads.map((payload) => fromBinary(AgentEventEnvelopeSchema, payload))
    } catch {
      throw new ClientError('invalid event')
    }
  }

  async close(): Promise<void> {
    await this.reader.cancel().catch(() => undefined)
  }
}
