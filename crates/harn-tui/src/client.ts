import { create, fromBinary, toBinary } from '@bufbuild/protobuf'
import type { ImageAttachment } from './attachments'
import { FrameDecoder, MAX_FRAME_LEN } from './frame'
import {
  type AgentEventEnvelope,
  AgentEventEnvelopeSchema,
  type AnswerInput,
  AnswerInputSchema,
  ApprovalAnswerSchema,
  ApprovalDecision,
  ApprovalScope,
  type CancelPending,
  CancelPendingSchema,
  type CommandAck,
  CommandAckSchema,
  type ConversationList,
  ConversationListSchema,
  type ConversationRef,
  ConversationRefSchema,
  type ConversationSnapshot,
  ConversationSnapshotSchema,
  ConversationVisibility,
  CreateConversationSchema,
  ImageAttachmentSchema,
  type ModelList,
  ModelListSchema,
  type ImageAttachment as ProtoImageAttachment,
  type QueuePrompt,
  QueuePromptSchema,
  type ServerInfo,
  ServerInfoSchema,
  type SteerPrompt,
  SteerPromptSchema,
  type SubAgentCancel,
  SubAgentCancelSchema,
  type SubAgentResume,
  SubAgentResumeSchema,
  UiCommandSchema,
} from './gen/harn_pb'

export const SOURCE = 'tui'
export const PROTOBUF_CONTENT_TYPE = 'application/x-protobuf'
export const EVENT_STREAM_CONTENT_TYPE = 'application/x-harn-events'
const MAX_SESSION_BYTES = 32 * 1024 * 1024

export class ClientError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'ClientError'
  }
}

let nextId = 1

export function newCommandId(): string {
  const id = `tui-${process.pid}-${nextId}`
  nextId += 1
  return id
}

export async function fetchInfo(baseUrl: string, signal?: AbortSignal): Promise<ServerInfo> {
  const bytes = await request(baseUrl, '/v1/info', { method: 'GET', signal })
  return fromBinary(ServerInfoSchema, bytes)
}

export async function listModels(baseUrl: string, signal?: AbortSignal): Promise<ModelList> {
  const bytes = await request(baseUrl, '/v1/models', { method: 'GET', signal })
  return fromBinary(ModelListSchema, bytes)
}

export async function setModel(
  baseUrl: string,
  conversationId: string,
  model: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'setModel',
    value: { model },
  })
}

export async function setThinking(
  baseUrl: string,
  conversationId: string,
  level: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'setThinking',
    value: { level },
  })
}

export async function submit(
  baseUrl: string,
  conversationId: string,
  text: string,
  images: readonly ImageAttachment[] = [],
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'submit',
    value: {
      text,
      images: images.map((image) =>
        create(ImageAttachmentSchema, {
          data: image.data,
          mediaType: image.mediaType,
          filename: image.filename,
        }),
      ),
    },
  })
}

export async function queuePrompt(
  baseUrl: string,
  conversationId: string,
  text: string,
  images: readonly ImageAttachment[] = [],
  unattended = false,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'queuePrompt',
    value: create(QueuePromptSchema, {
      text,
      unattended,
      images: images.map((image) =>
        create(ImageAttachmentSchema, {
          data: image.data,
          mediaType: image.mediaType,
          filename: image.filename,
        }),
      ),
    }),
  })
}

export async function steerPrompt(
  baseUrl: string,
  conversationId: string,
  text: string,
  images: readonly ImageAttachment[] = [],
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'steerPrompt',
    value: create(SteerPromptSchema, {
      text,
      images: images.map((image) =>
        create(ImageAttachmentSchema, {
          data: image.data,
          mediaType: image.mediaType,
          filename: image.filename,
        }),
      ),
    }),
  })
}

export async function cancelPending(
  baseUrl: string,
  conversationId: string,
  pendingCommandId: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'cancelPending',
    value: create(CancelPendingSchema, { commandId: pendingCommandId }),
  })
}

export async function cancel(
  baseUrl: string,
  conversationId: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, { case: 'cancel', value: {} })
}

export async function cancelAgent(
  baseUrl: string,
  conversationId: string,
  agentId: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'subAgentCancel',
    value: create(SubAgentCancelSchema, { agentId }),
  })
}

export async function resumeAgent(
  baseUrl: string,
  conversationId: string,
  agentId: string,
  prompt: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'subAgentResume',
    value: create(SubAgentResumeSchema, { agentId, prompt }),
  })
}

export type QuestionAnswer =
  | { case: 'text'; value: string }
  | { case: 'boolean'; value: boolean }
  | { case: 'select'; value: string }
  | { case: 'cancelled'; value: boolean }
  | {
      case: 'approval'
      value: {
        decision: 'allow' | 'deny'
        scope: 'once' | 'session' | 'project'
      }
    }

export async function answerQuestion(
  baseUrl: string,
  conversationId: string,
  requestId: string,
  answer: QuestionAnswer,
  agentId = '',
  signal?: AbortSignal,
): Promise<CommandAck> {
  const encoded =
    answer.case === 'approval'
      ? {
          case: 'approval' as const,
          value: create(ApprovalAnswerSchema, {
            decision:
              answer.value.decision === 'allow' ? ApprovalDecision.ALLOW : ApprovalDecision.DENY,
            scope:
              answer.value.scope === 'session'
                ? ApprovalScope.SESSION
                : answer.value.scope === 'project'
                  ? ApprovalScope.PROJECT
                  : ApprovalScope.ONCE,
          }),
        }
      : answer
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'answerInput',
    value: create(AnswerInputSchema, { requestId, answer: encoded, agentId }),
  })
}

export async function listConversations(
  baseUrl: string,
  signal?: AbortSignal,
): Promise<ConversationList> {
  const bytes = await request(baseUrl, '/v1/conversations', { method: 'GET', signal })
  return fromBinary(ConversationListSchema, bytes)
}

export async function createConversation(
  baseUrl: string,
  signal?: AbortSignal,
): Promise<ConversationRef> {
  const body = toBinary(
    CreateConversationSchema,
    create(CreateConversationSchema, { visibility: ConversationVisibility.USER }),
  )
  const bytes = await request(baseUrl, '/v1/conversations', {
    method: 'POST',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(ConversationRefSchema, bytes)
}

export async function clearConversations(baseUrl: string, signal?: AbortSignal): Promise<void> {
  await request(baseUrl, '/v1/conversations', { method: 'DELETE', signal })
}

export async function fetchConversation(
  baseUrl: string,
  conversationId: string,
  signal?: AbortSignal,
): Promise<ConversationSnapshot> {
  const bytes = await request(
    baseUrl,
    conversationPath(conversationId),
    { method: 'GET', signal },
    MAX_SESSION_BYTES,
  )
  return fromBinary(ConversationSnapshotSchema, bytes)
}

export async function compactSession(
  baseUrl: string,
  conversationId: string,
  instructions: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'compact',
    value: { instructions },
  })
}

export async function forkSession(
  baseUrl: string,
  conversationId: string,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'fork',
    value: { entryId: '' },
  })
}

export async function branchSession(
  baseUrl: string,
  conversationId: string,
  entryId: string,
  summarize: boolean,
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'branch',
    value: { entryId, summarize },
  })
}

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
    const chunk = await this.reader.read()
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

async function post(
  baseUrl: string,
  conversationId: string,
  commandId: string,
  signal: AbortSignal | undefined,
  command:
    | {
        case: 'submit'
        value: {
          text: string
          images: ProtoImageAttachment[]
        }
      }
    | { case: 'cancel'; value: Record<string, never> }
    | { case: 'setModel'; value: { model: string } }
    | { case: 'setThinking'; value: { level: string } }
    | { case: 'compact'; value: { instructions: string } }
    | { case: 'fork'; value: { entryId: string } }
    | { case: 'branch'; value: { entryId: string; summarize: boolean } }
    | { case: 'queuePrompt'; value: QueuePrompt }
    | { case: 'steerPrompt'; value: SteerPrompt }
    | { case: 'cancelPending'; value: CancelPending }
    | {
        case: 'answerInput'
        value: AnswerInput
      }
    | {
        case: 'subAgentCancel'
        value: SubAgentCancel
      }
    | {
        case: 'subAgentResume'
        value: SubAgentResume
      },
): Promise<CommandAck> {
  const body = toBinary(
    UiCommandSchema,
    create(UiCommandSchema, {
      commandId,
      source: SOURCE,
      command,
    }),
  )
  const bytes = await request(baseUrl, conversationCommandPath(conversationId), {
    method: 'POST',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(CommandAckSchema, bytes)
}

async function request(
  baseUrl: string,
  path: string,
  init: RequestInit,
  limit = MAX_FRAME_LEN,
): Promise<Uint8Array> {
  let response: Response
  try {
    response = await fetch(endpoint(baseUrl, path), init)
  } catch (err) {
    throw connectionError(err)
  }
  const bytes = new Uint8Array(await response.arrayBuffer())
  if (bytes.byteLength > limit) throw new ClientError('response too large')
  if (!response.ok) throw new ClientError(statusMessage(response.status, bytes))
  return bytes
}

function endpoint(baseUrl: string, path: string): string {
  return new URL(path, `${baseUrl}/`).toString()
}

function conversationPath(conversationId: string): string {
  return `/v1/conversations/${encodeURIComponent(conversationId)}`
}

function conversationEventsPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/events`
}

function conversationCommandPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/command`
}

function connectionError(err: unknown): ClientError {
  if (isAbort(err)) throw err
  return new ClientError('server unavailable')
}

function statusMessage(status: number, bytes: Uint8Array): string {
  const text = new TextDecoder()
    .decode(bytes)
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .trim()
    .slice(0, 160)
  return text ? `http ${status}: ${text}` : `http ${status}`
}

export function isAbort(err: unknown): boolean {
  return err instanceof Error && err.name === 'AbortError'
}
