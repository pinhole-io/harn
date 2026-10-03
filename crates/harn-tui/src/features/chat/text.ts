export const MAX_PROMPT_BYTES = 16 * 1024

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
