import { imageDisplayText } from './attachments'
import {
  type AgentEventEnvelope,
  type InputRequest,
  type SessionEntry,
  type SessionSnapshot,
  type SubAgentSummary,
  ToolPhase,
} from './gen/harn_pb'

export const MAX_PROMPT_BYTES = 16 * 1024

export type View =
  | { kind: 'ignore' }
  | { kind: 'delta'; text: string }
  | { kind: 'reasoning'; text: string }
  | { kind: 'assistant'; text: string; usage?: UsageCounts }
  | { kind: 'error'; text: string }
  | { kind: 'tool'; name: string; detail: string; state: ToolState }
  | { kind: 'question'; question: InputQuestion }
  | { kind: 'subAgent'; summary: SubAgentSummary }

export type Role = 'user' | 'assistant' | 'reasoning' | 'error' | 'tool'

export type ToolState = 'run' | 'ok' | 'fail'

export type InputQuestion =
  | { requestId: string; agentId?: string; prompt: string; kind: 'text' }
  | { requestId: string; agentId?: string; prompt: string; kind: 'boolean'; defaultValue: boolean }
  | {
      requestId: string
      agentId?: string
      prompt: string
      kind: 'select'
      options: { value: string; label: string }[]
    }
  | {
      requestId: string
      agentId?: string
      prompt: string
      kind: 'approval'
      tool: string
      resources: string[]
      detail: string
    }

export type Line = {
  role: Role
  text: string
  toolName?: string
  toolState?: ToolState
  toolStarted?: number
  toolMs?: number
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
  agents: SubAgentSummary[]
}

export function emptySession(): Session {
  return { lines: [], busy: false, commandId: null, sawDelta: false, usage: null, agents: [] }
}

export type BranchChoice = {
  id: string
  text: string
  active: boolean
}

/** Entries from the root to the current leaf. */
export function activeEntries(snapshot: SessionSnapshot): SessionEntry[] {
  if (!snapshot.leafId) return []
  const byId = new Map(snapshot.entries.map((entry) => [entry.id, entry]))
  const reversed: SessionEntry[] = []
  const seen = new Set<string>()
  let cursor = snapshot.leafId
  while (cursor && !seen.has(cursor)) {
    const entry = byId.get(cursor)
    if (!entry) break
    seen.add(cursor)
    reversed.push(entry)
    cursor = entry.parentId
  }
  return reversed.reverse()
}

/** Render the active path with the live transcript line model. */
export function sessionFromSnapshot(
  snapshot: SessionSnapshot,
  agents: readonly SubAgentSummary[] = [],
): Session {
  const lines: Line[] = []
  let usage: UsageCounts | null = null
  for (const entry of activeEntries(snapshot)) {
    const body = entry.body
    if (body.case === 'user') {
      lines.push({
        role: 'user',
        text: imageDisplayText(body.value.text, body.value.images),
      })
    } else if (body.case === 'assistant') {
      if (body.value.reasoning) lines.push({ role: 'reasoning', text: body.value.reasoning })
      lines.push({ role: 'assistant', text: body.value.text })
      if (body.value.promptTokens !== undefined) {
        usage = { prompt: body.value.promptTokens, cached: body.value.cachedTokens ?? 0 }
      }
    } else if (body.case === 'tool') {
      const view = toolView(body.value)
      if (view.kind === 'tool') lines.push(toolLine(view.name, view.detail, view.state, ''))
    } else if (body.case === 'compaction') {
      lines.push({ role: 'assistant', text: `Summary: ${body.value.summary}` })
    } else if (body.case === 'branchSummary' && body.value.summary) {
      lines.push({ role: 'assistant', text: `Branch: ${body.value.summary}` })
    }
  }
  return { lines, busy: false, commandId: null, sawDelta: false, usage, agents: [...agents] }
}

/** User messages in the file, including ones off the active path. */
export function branchChoices(snapshot: SessionSnapshot): BranchChoice[] {
  const active = new Set(activeEntries(snapshot).map((entry) => entry.id))
  const choices: BranchChoice[] = []
  for (const entry of snapshot.entries) {
    if (entry.body.case !== 'user') continue
    const text = imageDisplayText(entry.body.value.text, entry.body.value.images)
      .replace(/\s+/g, ' ')
      .trim()
    choices.push({
      id: entry.id,
      text: text.length > 80 ? text.slice(0, 80) : text,
      active: active.has(entry.id),
    })
  }
  return choices
}

/** All visible session entries for Pi-style tree navigation. */
export function treeChoices(snapshot: SessionSnapshot): BranchChoice[] {
  const active = new Set(activeEntries(snapshot).map((entry) => entry.id))
  const choices: BranchChoice[] = []
  for (const entry of snapshot.entries) {
    const text = treeEntryText(entry)
    if (!text) continue
    choices.push({
      id: entry.id,
      text: clipChoice(text),
      active: active.has(entry.id),
    })
  }
  return choices
}

function treeEntryText(entry: SessionEntry): string | null {
  switch (entry.body.case) {
    case 'user':
      return imageDisplayText(entry.body.value.text, entry.body.value.images)
    case 'assistant':
      return `assistant: ${entry.body.value.text}`
    case 'tool':
      return `tool: ${entry.body.value.name}`
    case 'modelChange':
      return `model: ${entry.body.value.model}`
    case 'thinkingChange':
      return `thinking: ${entry.body.value.thinkingLevel}`
    case 'compaction':
      return `summary: ${entry.body.value.summary}`
    case 'branchSummary':
      return entry.body.value.summary ? `branch: ${entry.body.value.summary}` : null
    default:
      return null
  }
}

function clipChoice(text: string): string {
  const compact = text.replace(/\s+/g, ' ').trim()
  return compact.length > 80 ? compact.slice(0, 80) : compact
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

const MAX_TOOL_DETAIL = 120
const TOOL_KEYS = ['command', 'path', 'query', 'pattern', 'url'] as const

/** A short label for a tool call. File bodies stay out of the line. */
export function toolDetail(argumentsJson: string): string {
  let parsed: unknown
  try {
    parsed = JSON.parse(argumentsJson)
  } catch {
    return ''
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return ''
  const record = parsed as Record<string, unknown>
  for (const key of TOOL_KEYS) {
    const value = record[key]
    if (typeof value === 'string' && value.trim() !== '') return clip(value)
  }
  const paths = record.paths
  if (Array.isArray(paths)) {
    const names = paths.filter(
      (item): item is string => typeof item === 'string' && item.trim() !== '',
    )
    if (names.length > 0) return clip(names.join(' '))
  }
  return ''
}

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
          )
          return { session: { ...session, lines }, done: false }
        }
      }
    }
    lines.push(toolLine(view.name, view.detail, view.state, '', now))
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

/** Elapsed tool time for the transcript. */
export function formatToolTime(ms: number): string {
  const elapsed = Math.max(0, Math.round(ms))
  if (elapsed < 1000) return `${elapsed}ms`
  if (elapsed < 10_000) return `${(elapsed / 1000).toFixed(1)}s`
  return `${Math.round(elapsed / 1000)}s`
}

export function failTurn(session: Session, message: string): Session {
  return applyView(session, { kind: 'error', text: message }).session
}

/** A local transcript line. It does not start a model turn. */
export function localNotice(session: Session, text: string): Session {
  return { ...session, lines: [...session.lines, { role: 'assistant', text }] }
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

function toolView(value: {
  name: string
  phase: ToolPhase
  ok: boolean
  error: string
  arguments: string
}): View {
  const name = value.name.trim() || 'tool'
  const detail = value.phase === ToolPhase.CALL ? toolDetail(value.arguments) : clip(value.error)
  if (value.phase === ToolPhase.CALL) return { kind: 'tool', name, detail, state: 'run' }
  if (value.phase === ToolPhase.RESULT && value.ok)
    return { kind: 'tool', name, detail: '', state: 'ok' }
  if (value.phase === ToolPhase.RESULT || value.phase === ToolPhase.BLOCKED) {
    return { kind: 'tool', name, detail, state: 'fail' }
  }
  return { kind: 'ignore' }
}

function toolLine(
  name: string,
  detail: string,
  state: ToolState,
  reason: string,
  started?: number,
  elapsed?: number,
): Line {
  const text = state === 'fail' && reason ? joinDetail(detail, reason) : detail
  return {
    role: 'tool',
    text,
    toolName: name,
    toolState: state,
    toolStarted: started,
    toolMs: elapsed,
  }
}

function joinDetail(detail: string, reason: string): string {
  if (!detail) return reason
  if (!reason || detail === reason) return detail
  return clip(`${detail} · ${reason}`)
}

function clip(value: string): string {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (cleaned.length <= MAX_TOOL_DETAIL) return cleaned
  return `${cleaned.slice(0, MAX_TOOL_DETAIL)}…`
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
