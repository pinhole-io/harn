import type { Line, ToolState } from './types'

const MAX_TOOL_DETAIL = 120
const MAX_DIFF_CHARS = 12_000
const MAX_DIFF_LINES = 200
const TOOL_KEYS = ['command', 'path', 'query', 'pattern', 'url'] as const

/** Short label and optional diff body for a tool call. */
export function toolPresentation(
  name: string,
  argumentsJson: string,
): { detail: string; diff: string } {
  let parsed: unknown
  try {
    parsed = JSON.parse(argumentsJson)
  } catch {
    return { detail: '', diff: '' }
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { detail: '', diff: '' }
  }
  const record = parsed as Record<string, unknown>
  if (name === 'plan') {
    return { detail: sanitizeToolDetail(planDetail(record)), diff: '' }
  }
  if (name === 'apply_patch') {
    const patch = typeof record.patch === 'string' ? record.patch : ''
    if (!patch || patch === '[REDACTED]') return { detail: '', diff: '' }
    return {
      detail: sanitizeToolDetail(patchPaths(patch)),
      diff: clipDiff(patch),
    }
  }
  for (const key of TOOL_KEYS) {
    const value = record[key]
    if (typeof value === 'string' && value.trim() !== '') {
      return { detail: sanitizeToolDetail(value), diff: '' }
    }
  }
  const paths = record.paths
  if (Array.isArray(paths)) {
    const names = paths.filter(
      (item): item is string => typeof item === 'string' && item.trim() !== '',
    )
    if (names.length > 0) return { detail: sanitizeToolDetail(names.join(' ')), diff: '' }
  }
  return { detail: '', diff: '' }
}

/** A short label for a tool call. File bodies stay out of the line. */
export function toolDetail(argumentsJson: string, toolName = ''): string {
  return toolPresentation(toolName, argumentsJson).detail
}

/** Elapsed tool time for the transcript. */
export function formatToolTime(ms: number): string {
  const elapsed = Math.max(0, Math.round(ms))
  if (elapsed < 1000) return `${elapsed}ms`
  if (elapsed < 10_000) return `${(elapsed / 1000).toFixed(1)}s`
  return `${Math.round(elapsed / 1000)}s`
}

export function toolLine(
  name: string,
  detail: string,
  state: ToolState,
  reason: string,
  started?: number,
  elapsed?: number,
  diff = '',
  callId = '',
  owner = '',
): Line {
  const text = state === 'fail' && reason ? joinDetail(detail, reason) : detail
  return {
    role: 'tool',
    text,
    toolName: name,
    toolState: state,
    toolStarted: started,
    toolMs: elapsed,
    toolDiff: diff || undefined,
    ...(callId ? { toolCallId: callId } : {}),
    ...(owner ? { toolOwner: owner } : {}),
  }
}

export type ToolView = {
  name: string
  detail: string
  state: ToolState
  diff?: string
  callId?: string
  owner?: string
}

/** Fold a tool result into the open call with the same id and owner. */
export function mergeToolView(lines: Line[], view: ToolView, now = Date.now()): Line[] {
  const next = [...lines]
  if (view.state !== 'run') {
    for (let index = next.length - 1; index >= 0; index -= 1) {
      const line = next[index]
      if (!line) break
      if (line.role === 'user') break
      if (line.role === 'tool' && line.toolState === 'run' && sameTool(line, view)) {
        const elapsed =
          line.toolStarted === undefined ? undefined : Math.max(0, now - line.toolStarted)
        const text = view.state === 'ok' && view.detail ? view.detail : line.text
        next[index] = toolLine(
          view.name,
          text,
          view.state,
          view.state === 'fail' ? view.detail : '',
          line.toolStarted,
          elapsed,
          view.diff ?? line.toolDiff,
          line.toolCallId ?? view.callId ?? '',
          line.toolOwner ?? view.owner ?? '',
        )
        return next
      }
    }
  }
  next.push(
    toolLine(
      view.name,
      view.detail,
      view.state,
      '',
      now,
      undefined,
      view.diff,
      view.callId ?? '',
      view.owner ?? '',
    ),
  )
  return next
}

function sameTool(line: Line, view: ToolView): boolean {
  const callId = view.callId ?? ''
  const owner = view.owner ?? ''
  if (callId) return line.toolCallId === callId && (line.toolOwner ?? '') === owner
  if (line.toolCallId) return false
  return line.toolName === view.name && (line.toolOwner ?? '') === owner
}

export function sanitizeToolDetail(value: string): string {
  const cleaned = value
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (cleaned.length <= MAX_TOOL_DETAIL) return cleaned
  return `${cleaned.slice(0, MAX_TOOL_DETAIL)}…`
}

function joinDetail(detail: string, reason: string): string {
  if (!detail) return reason
  if (!reason || detail === reason) return detail
  return sanitizeToolDetail(`${detail} · ${reason}`)
}

function planDetail(record: Record<string, unknown>): string {
  const action = typeof record.action === 'string' ? record.action.trim() : ''
  const id = typeof record.plan_id === 'string' ? record.plan_id.trim() : ''
  const title = typeof record.title === 'string' ? record.title.trim() : ''
  return [action, id, title].filter((part) => part !== '').join(' ')
}

function patchPaths(patch: string): string {
  const paths: string[] = []
  for (const line of patch.split(/\r?\n/)) {
    for (const prefix of ['*** Update File: ', '*** Add File: ', '*** Delete File: ']) {
      if (line.startsWith(prefix)) {
        const path = line.slice(prefix.length).trim()
        if (path) paths.push(path)
      }
    }
  }
  return paths.join(' ')
}

function clipDiff(patch: string): string {
  const cleaned = patch
    .replace(/\u0000/g, '')
    .replace(/\r\n/g, '\n')
    .replace(/\r/g, '\n')
    .trimEnd()
  const lines = cleaned.split('\n')
  if (lines.length <= MAX_DIFF_LINES && cleaned.length <= MAX_DIFF_CHARS) return cleaned
  const clipped: string[] = []
  let chars = 0
  for (const line of lines) {
    if (clipped.length >= MAX_DIFF_LINES || chars + line.length > MAX_DIFF_CHARS) break
    clipped.push(line)
    chars += line.length + 1
  }
  clipped.push('…')
  return clipped.join('\n')
}
