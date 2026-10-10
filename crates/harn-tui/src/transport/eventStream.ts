import { fromBinary } from '@bufbuild/protobuf'

import { type AgentEventEnvelope, AgentEventEnvelopeSchema } from '../gen/harn_pb'
import { EVENT_STREAM_CONTENT_TYPE } from './constants'
import { ClientError, connectionError, statusMessage } from './errors'
import { FrameDecoder } from './frame'
import { conversationEventsPath, endpoint } from './urls'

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
    let response: Response
    try {
      response = await fetch(
        `${endpoint(baseUrl, conversationEventsPath(conversationId))}?after=${after.toString()}`,
        {
          headers: { accept: EVENT_STREAM_CONTENT_TYPE },
          signal,
        },
      )
    } catch (err) {
      throw connectionError(err)
    }
    if (!response.ok) {
      throw new ClientError(
        statusMessage(response.status, new Uint8Array(await response.arrayBuffer())),
      )
    }
    if (!response.body) throw new ClientError('server unavailable')
    return new EventStream(response.body)
  }

  /** Complete frames from the next chunk. `null` means the body ended. */
  async nextBatch(): Promise<AgentEventEnvelope[] | null> {
    let chunk: Awaited<ReturnType<ReadableStreamDefaultReader<Uint8Array>['read']>>
    try {
      chunk = await this.reader.read()
    } catch (err) {
      throw connectionError(err)
    }
    if (chunk.done) return null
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
