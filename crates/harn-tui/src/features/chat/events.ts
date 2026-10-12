import { type AgentEventEnvelope, type InputRequest, ToolPhase } from '../../gen/harn_pb'
import { sanitizeToolDetail, toolPresentation } from './tools'
import type { UsageCounts, View } from './types'

export function viewEvent(envelope: AgentEventEnvelope, commandId: string): View {
  const body = envelope.event?.event
  if (!body?.case) return { kind: 'ignore' }
  switch (body.case) {
    case 'delta':
      return body.value.commandId === commandId
        ? { kind: 'delta', text: body.value.text }
        : { kind: 'ignore' }
    case 'reasoning':
      return body.value.commandId === commandId
        ? { kind: 'reasoning', text: body.value.text }
        : { kind: 'ignore' }
    case 'assistant':
      if (body.value.commandId !== commandId) return { kind: 'ignore' }
      return assistantView(body.value.text, readUsage(body.value))
    case 'error':
      return { kind: 'error', text: body.value.message }
    case 'tool':
      return body.value.commandId === commandId ? toolView(body.value) : { kind: 'ignore' }
    case 'subAgentUpdate':
      return body.value.summary
        ? { kind: 'subAgent', summary: body.value.summary }
        : { kind: 'ignore' }
    case 'inputRequest':
      if (body.value.commandId !== commandId) return { kind: 'ignore' }
      return inputQuestionView(body.value)
    default:
      return { kind: 'ignore' }
  }
}

export function toolView(value: {
  name: string
  phase: ToolPhase
  ok: boolean
  error: string
  arguments: string
}): View {
  const name = value.name.trim() || 'tool'
  if (value.phase === ToolPhase.CALL) {
    const { detail, diff } = toolPresentation(name, value.arguments)
    return { kind: 'tool', name, detail, state: 'run', diff: diff || undefined }
  }
  const detail = sanitizeToolDetail(value.error)
  if (value.phase === ToolPhase.RESULT && value.ok) {
    const presented = toolPresentation(name, value.arguments)
    return {
      kind: 'tool',
      name,
      detail: presented.detail,
      state: 'ok',
      diff: presented.diff || undefined,
    }
  }
  if (value.phase === ToolPhase.RESULT || value.phase === ToolPhase.BLOCKED) {
    return { kind: 'tool', name, detail, state: 'fail' }
  }
  return { kind: 'ignore' }
}

function assistantView(text: string, usage: UsageCounts | undefined): View {
  return usage ? { kind: 'assistant', text, usage } : { kind: 'assistant', text }
}

function inputQuestionView(value: InputRequest): View {
  const prompt = questionText(value.prompt)
  if (!value.requestId || !prompt) return { kind: 'ignore' }
  if (value.question.case === 'text') {
    return {
      kind: 'question',
      question: {
        requestId: value.requestId,
        agentId: value.agentId || undefined,
        prompt,
        kind: 'text',
      },
    }
  }
  if (value.question.case === 'boolean') {
    return {
      kind: 'question',
      question: {
        requestId: value.requestId,
        agentId: value.agentId || undefined,
        prompt,
        kind: 'boolean',
        defaultValue: value.question.value.defaultValue,
      },
    }
  }
  if (value.question.case === 'select') {
    const options = value.question.value.options
      .map((option) => ({
        value: questionValue(option.value),
        label: questionText(option.label),
      }))
      .filter((option) => option.value && option.label)
    if (options.length === 0) return { kind: 'ignore' }
    return {
      kind: 'question',
      question: {
        requestId: value.requestId,
        agentId: value.agentId || undefined,
        prompt,
        kind: 'select',
        options,
      },
    }
  }
  if (value.question.case === 'approval') {
    const tool = questionText(value.question.value.tool)
    const resources = value.question.value.resources.map(questionText).filter(Boolean)
    const detail = questionText(value.question.value.detail)
    const context = [tool, resources.join(', '), detail].filter(Boolean).join(' · ')
    return {
      kind: 'question',
      question: {
        requestId: value.requestId,
        agentId: value.agentId || undefined,
        prompt: questionText(`${prompt} [${context}]`),
        kind: 'approval',
        tool,
        resources,
        detail,
      },
    }
  }
  return { kind: 'ignore' }
}

function readUsage(value: {
  promptTokens?: number
  cachedTokens?: number
}): UsageCounts | undefined {
  if (value.promptTokens === undefined && value.cachedTokens === undefined) return undefined
  return { prompt: value.promptTokens ?? 0, cached: value.cachedTokens ?? 0 }
}

function questionText(value: string): string {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  return cleaned.length <= 512 ? cleaned : `${cleaned.slice(0, 512)}…`
}

function questionValue(value: string): string {
  return value.replace(/[\u0000-\u001f\u007f]/g, ' ')
}
