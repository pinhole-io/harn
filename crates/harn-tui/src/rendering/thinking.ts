export const THINKING_FRAMES = ['.', '..', '...'] as const

export function thinkingFrame(tick: number): string {
  return THINKING_FRAMES[tick % THINKING_FRAMES.length] ?? '...'
}
