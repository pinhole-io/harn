import type { AgentEventEnvelope } from './gen/harn_pb'

export const MAX_PROMPT_BYTES = 16 * 1024

export type View =
  | { kind: 'ignore' }
  | { kind: 'delta'; text: string }
  | { kind: 'reasoning'; text: string }
  | { kind: 'assistant'; text: string; usage?: UsageCounts }
  | { kind: 'error'; text: string }

export type Role = 'user' | 'assistant' | 'reasoning' | 'error'

export type Line = {
  role: Role
  text: string
}

export type UsageCounts = {
  prompt: number
  cached: number
}

export type Session = {
  lines: Line[]
  busy: boolean
  commandId: string | null
  sawDelta: boolean
  usage: UsageCounts | null
}

export function emptySession(): Session {
  return { lines: [], busy: false, commandId: null, sawDelta: false, usage: null }
}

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
    default:
      return { kind: 'ignore' }
  }
}

export function beginTurn(session: Session, text: string): Session {
  return {
    lines: [...session.lines, { role: 'user', text }],
    busy: true,
    commandId: null,
    sawDelta: false,
    usage: session.usage,
  }
}

export function noteCommand(session: Session, commandId: string): Session {
  return { ...session, commandId }
}

export function applyView(session: Session, view: View): { session: Session; done: boolean } {
  if (view.kind === 'ignore') return { session, done: false }
  if (view.kind === 'delta') {
    const lines = [...session.lines]
    const last = lines[lines.length - 1]
    if (session.sawDelta && last?.role === 'assistant') {
      lines[lines.length - 1] = { role: 'assistant', text: last.text + view.text }
    } else {
      lines.push({ role: 'assistant', text: view.text })
    }
    return { session: { ...session, lines, sawDelta: true }, done: false }
  }
  if (view.kind === 'reasoning') {
    const lines = [...session.lines]
    const last = lines[lines.length - 1]
    if (last?.role === 'reasoning') {
      lines[lines.length - 1] = { role: 'reasoning', text: last.text + view.text }
    } else {
      lines.push({ role: 'reasoning', text: view.text })
    }
    return { session: { ...session, lines }, done: false }
  }
  if (view.kind === 'assistant') {
    const lines: Line[] = session.sawDelta
      ? session.lines
      : [...session.lines, { role: 'assistant', text: view.text }]
    return { session: idle(session, lines, view.usage), done: true }
  }
  return {
    session: idle(session, [...session.lines, { role: 'error', text: plain(view.text) }]),
    done: true,
  }
}

export function failTurn(session: Session, message: string): Session {
  return applyView(session, { kind: 'error', text: message }).session
}

export function promptProblem(text: string): string | null {
  if (text.includes('\0')) return 'prompt rejected'
  if (new TextEncoder().encode(text).byteLength > MAX_PROMPT_BYTES) return 'prompt too long'
  return null
}

export function plain(value: string): string {
  const cleaned = value.replace(/[\u0000-\u001f\u007f]/g, ' ').trim()
  if (!cleaned) return 'turn failed'
  return cleaned.length > 512 ? cleaned.slice(0, 512) : cleaned
}

function idle(session: Session, lines: Line[], usage?: UsageCounts): Session {
  return {
    lines,
    busy: false,
    commandId: null,
    sawDelta: false,
    usage: usage ?? session.usage,
  }
}

function assistantView(text: string, usage: UsageCounts | undefined): View {
  return usage ? { kind: 'assistant', text, usage } : { kind: 'assistant', text }
}

function readUsage(value: {
  promptTokens?: number
  cachedTokens?: number
}): UsageCounts | undefined {
  if (value.promptTokens === undefined && value.cachedTokens === undefined) return undefined
  return { prompt: value.promptTokens ?? 0, cached: value.cachedTokens ?? 0 }
}
