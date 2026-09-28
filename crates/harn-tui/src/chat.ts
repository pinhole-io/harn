import type { AgentEventEnvelope } from './gen/harn_pb'

export const MAX_PROMPT_BYTES = 16 * 1024

export type View =
  | { kind: 'ignore' }
  | { kind: 'delta'; text: string }
  | { kind: 'assistant'; text: string }
  | { kind: 'error'; text: string }

export type Role = 'user' | 'assistant' | 'error'

export type Line = {
  role: Role
  text: string
}

export type Session = {
  lines: Line[]
  busy: boolean
  commandId: string | null
  sawDelta: boolean
}

export function emptySession(): Session {
  return { lines: [], busy: false, commandId: null, sawDelta: false }
}

export function viewEvent(envelope: AgentEventEnvelope, commandId: string): View {
  const body = envelope.event?.event
  if (!body?.case) return { kind: 'ignore' }
  switch (body.case) {
    case 'delta':
      return body.value.commandId === commandId
        ? { kind: 'delta', text: body.value.text }
        : { kind: 'ignore' }
    case 'assistant':
      return body.value.commandId === commandId
        ? { kind: 'assistant', text: body.value.text }
        : { kind: 'ignore' }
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
  if (view.kind === 'assistant') {
    const lines: Line[] = session.sawDelta
      ? session.lines
      : [...session.lines, { role: 'assistant', text: view.text }]
    return { session: idle(lines), done: true }
  }
  return {
    session: idle([...session.lines, { role: 'error', text: plain(view.text) }]),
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

function idle(lines: Line[]): Session {
  return { lines, busy: false, commandId: null, sawDelta: false }
}
