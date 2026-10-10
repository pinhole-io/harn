import { plain } from './text'
import { toolLine } from './tools'
import type { Line, Role, Session, UsageCounts, View } from './types'

export function beginTurn(session: Session, text: string): Session {
  return {
    lines: [...session.lines, { role: 'user', text }],
    busy: true,
    commandId: null,
    sawDelta: false,
    usage: session.usage,
    agents: session.agents,
  }
}

export function noteCommand(session: Session, commandId: string): Session {
  return { ...session, commandId }
}

export function applyView(
  session: Session,
  view: View,
  now = Date.now(),
): { session: Session; done: boolean } {
  if (view.kind === 'ignore') return { session, done: false }
  if (view.kind === 'delta') {
    const lines = [...session.lines]
    const index = openLine(lines, 'assistant')
    if (index >= 0) {
      const line = lines[index]
      lines[index] = { role: 'assistant', text: `${line?.text ?? ''}${view.text}` }
    } else {
      lines.push({ role: 'assistant', text: view.text })
    }
    return { session: { ...session, lines, sawDelta: true }, done: false }
  }
  if (view.kind === 'reasoning') {
    const lines = [...session.lines]
    const index = openLine(lines, 'reasoning')
    if (index >= 0) {
      const line = lines[index]
      lines[index] = { role: 'reasoning', text: `${line?.text ?? ''}${view.text}` }
    } else {
      lines.push({ role: 'reasoning', text: view.text })
    }
    return { session: { ...session, lines }, done: false }
  }
  if (view.kind === 'tool') {
    const lines = [...session.lines]
    if (view.state !== 'run') {
      for (let index = lines.length - 1; index >= 0; index -= 1) {
        const line = lines[index]
        if (!line) break
        if (line.role === 'user') break
        if (line.role === 'tool' && line.toolState === 'run' && line.toolName === view.name) {
          const elapsed =
            line.toolStarted === undefined ? undefined : Math.max(0, now - line.toolStarted)
          lines[index] = toolLine(
            view.name,
            line.text,
            view.state,
            view.detail,
            line.toolStarted,
            elapsed,
            line.toolDiff,
          )
          return { session: { ...session, lines }, done: false }
        }
      }
    }
    lines.push(toolLine(view.name, view.detail, view.state, '', now, undefined, view.diff))
    return { session: { ...session, lines }, done: false }
  }
  if (view.kind === 'question') return { session, done: false }
  if (view.kind === 'subAgent') {
    const agents = session.agents.filter((agent) => agent.id !== view.summary.id)
    agents.push(view.summary)
    return { session: { ...session, agents }, done: false }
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

/** A local transcript line. It does not start a model turn. */
export function localNotice(session: Session, text: string): Session {
  return { ...session, lines: [...session.lines, { role: 'assistant', text }] }
}

/** The last line when it already has `role`. A tool or another role starts a new line. */
function openLine(lines: readonly Line[], role: Role): number {
  const index = lines.length - 1
  if (index >= 0 && lines[index]?.role === role) return index
  return -1
}

function idle(session: Session, lines: Line[], usage?: UsageCounts): Session {
  return {
    lines,
    busy: false,
    commandId: null,
    sawDelta: false,
    usage: usage ?? session.usage,
    agents: session.agents,
  }
}
