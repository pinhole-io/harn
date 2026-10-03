import type { Line, ToolState } from './types'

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
    if (typeof value === 'string' && value.trim() !== '') return sanitizeToolDetail(value)
  }
  const paths = record.paths
  if (Array.isArray(paths)) {
    const names = paths.filter(
      (item): item is string => typeof item === 'string' && item.trim() !== '',
    )
    if (names.length > 0) return sanitizeToolDetail(names.join(' '))
  }
  return ''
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
