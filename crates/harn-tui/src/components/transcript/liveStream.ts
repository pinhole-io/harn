import type { Line } from '../../features/chat'

/** Stream the last reply or thought. Skip tool lines under it. */
export function liveStreamIndex(lines: readonly Line[], streaming: boolean): number {
  if (!streaming) return -1
  for (let index = lines.length - 1; index >= 0; index -= 1) {
    const role = lines[index]?.role
    if (role === 'assistant' || role === 'reasoning') return index
  }
  return -1
}
