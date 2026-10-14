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

/** Catalog has not answered yet. The meter shows `?` instead of a name guess. */
export type ContextWindowSource = 'pending' | 'ready' | 'failed'

/** Context window size used for the meter. Matches server `model_budget`. */
export function contextWindowTokens(
  model: string | undefined,
  known?: number | null,
): number {
  if (typeof known === 'number' && Number.isFinite(known) && known > 0) {
    return Math.floor(known)
  }
  const name = (model?.includes(':') ? model.slice(model.lastIndexOf(':') + 1) : (model ?? ''))
    .trim()
    .toLowerCase()
  if (name.includes('claude')) return 200_000
  if (name.includes('gemini')) return 1_000_000
  if (name.includes('gpt-4') || name.includes('gpt-5') || name.includes('gpt-6')) return 128_000
  return 64_000
}

/** Fill of the context window. Not cache-hit rate. */
export function contextFillPercent(
  prompt: number | undefined,
  model: string | undefined,
  known?: number | null,
  source: ContextWindowSource = 'ready',
): number | undefined {
  if (source === 'pending') return undefined
  if (prompt === undefined || prompt <= 0) return undefined
  const window = contextWindowTokens(model, known)
  if (window <= 0) return undefined
  return Math.max(0, Math.min(100, Math.round((prompt * 100) / window)))
}

export function meterLabel(
  prompt: number | undefined,
  _cached: number | undefined,
  model?: string,
  known?: number | null,
  source: ContextWindowSource = 'ready',
): string {
  const used = formatTokenCount(prompt ?? 0)
  if (source === 'pending') return `${used} / ?`
  const window = formatTokenCount(contextWindowTokens(model, known))
  const fill = contextFillPercent(prompt, model, known, source)
  return fill === undefined ? `${used} / ${window}` : `${used} / ${window} ${fill}%`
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
