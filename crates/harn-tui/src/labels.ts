export const EMPTY_PROMPT = 'Ask harn anything'
export const MODEL_LABEL = 'model · Ctrl+.'
export const TOKEN_LABEL = '0 tokens'

export function composerPlaceholder(busy: boolean): string {
  return busy ? 'Working...' : 'Accepting all tool requests...'
}

export function composerHint(busy: boolean): string {
  return busy ? 'Ctrl-C exit' : 'Enter send · Shift+Enter newline'
}

const MAX_CONTENT_LINES = 3
const BORDER_ROWS = 2

/** Box height is one content row by default, and at most three. */
export function composerSize(text: string): { box: number; content: number } {
  const rows = text.length === 0 ? 1 : text.split('\n').length
  const content = Math.min(MAX_CONTENT_LINES, Math.max(1, rows))
  return { box: content + BORDER_ROWS, content }
}
