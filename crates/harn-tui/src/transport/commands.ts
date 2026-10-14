import { create, fromBinary, toBinary } from '@bufbuild/protobuf'

import type { ImageAttachment } from '../features/attachments'
import type { QuestionAnswer } from '../features/questions/types'
import {
  type AnswerInput,
  AnswerInputSchema,
  ApprovalAnswerSchema,
  ApprovalDecision,
  ApprovalScope,
  type CancelPending,
  CancelPendingSchema,
  type CommandAck,
  CommandAckSchema,
  ImageAttachmentSchema,
  type ImageAttachment as ProtoImageAttachment,
  type InvokeSkill,
  InvokeSkillSchema,
  type QueuePrompt,
  QueuePromptSchema,
  type SteerPrompt,
  SteerPromptSchema,
  type SubAgentCancel,
  SubAgentCancelSchema,
  type SubAgentResume,
  SubAgentResumeSchema,
  UiCommandSchema,
} from '../gen/harn_pb'
import { newCommandId } from './commandId'
import { PROTOBUF_CONTENT_TYPE, SOURCE } from './constants'
import { request } from './request'
import { conversationCommandPath } from './urls'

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

export async function invokeSkill(
  baseUrl: string,
  conversationId: string,
  id: string,
  args = '',
  signal?: AbortSignal,
): Promise<CommandAck> {
  return post(baseUrl, conversationId, newCommandId(), signal, {
    case: 'invokeSkill',
    value: create(InvokeSkillSchema, { id, args }),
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
      }
    | {
        case: 'invokeSkill'
        value: InvokeSkill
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
