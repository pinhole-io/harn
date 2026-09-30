export const EMPTY_PROMPT = 'Ask harn anything'
export const TOKEN_LABEL = '0 tokens'

export function fpsLabel(fps: number): string {
  const rate = Number.isFinite(fps) ? Math.max(0, Math.round(fps)) : 0
  return `${rate} fps`
}

export function modelTitle(model: string, thinking = 'none', agentStatus = ''): string {
  const name = model.trim() === '' ? 'model' : model.trim()
  const level = thinking.trim() || 'none'
  return [name, level, 'Tab', agentStatus.trim()].filter(Boolean).join(' · ')
}

export function formatTokenCount(tokens: number): string {
  if (tokens >= 1_000_000) {
    const millions = tokens / 1_000_000
    return Number.isInteger(millions) || millions >= 10
      ? `${Math.round(millions)}M`
      : `${millions.toFixed(1)}M`
  }
  if (tokens >= 10_000) return `${Math.floor(tokens / 1_000)}k`
  if (tokens >= 1_000) {
    const thousands = tokens / 1_000
    return Number.isInteger(thousands) ? `${Math.round(thousands)}k` : `${thousands.toFixed(1)}k`
  }
  return String(tokens)
}

export function usageLabel(prompt: number | undefined): string {
  return `${formatTokenCount(prompt ?? 0)} tokens`
}

export function cachedLabel(
  prompt: number | undefined,
  cached: number | undefined,
): string | undefined {
  if (cached === undefined || cached <= 0) return undefined
  const percent = cacheHitPercent(prompt, cached)
  return percent === undefined ? undefined : `${percent}%`
}

export function meterLabel(prompt: number | undefined, cached: number | undefined): string {
  const cache = cachedLabel(prompt, cached)
  const tokens = usageLabel(prompt)
  return cache ? `${tokens} ${cache}` : tokens
}

function cacheHitPercent(prompt: number | undefined, cached: number): number | undefined {
  if (cached <= 0 || prompt === undefined || prompt <= 0) return undefined
  const total = cached > prompt ? prompt + cached : prompt
  return Math.max(0, Math.min(100, Math.round((cached * 100) / total)))
}

export function composerPlaceholder(busy: boolean): string {
  return busy ? 'Working...' : 'Accepting all tool requests...'
}

export function composerHint(busy: boolean): string {
  return busy ? 'Ctrl-C exit' : 'Enter send · Shift+Enter newline'
}

export function composerStatus(status: string): string {
  return `Ctrl+. open config  ${status}`
}

const MAX_CONTENT_LINES = 3
const BORDER_ROWS = 2

/** Box height is one content row by default, and at most three text rows. */
export function composerSize(text: string, attachments = 0): { box: number; content: number } {
  const rows = text.length === 0 ? 1 : text.split('\n').length
  const content = Math.min(MAX_CONTENT_LINES, Math.max(1, rows))
  return { box: content + (attachments > 0 ? 1 : 0) + BORDER_ROWS, content }
}
