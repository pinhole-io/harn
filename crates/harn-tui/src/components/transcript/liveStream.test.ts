import { expect, test } from 'bun:test'

import type { Line } from '../../features/chat'
import { liveStreamIndex } from './liveStream'

test('live stream stays on the reply above tools', () => {
  const lines: Line[] = [
    { role: 'user', text: 'hi' },
    { role: 'assistant', text: 'working' },
    { role: 'tool', text: 'apply_patch', toolName: 'apply_patch', toolState: 'ok' },
  ]
  expect(liveStreamIndex(lines, true)).toBe(1)
  expect(liveStreamIndex(lines, false)).toBe(-1)
})

test('live stream prefers the newest thought or reply', () => {
  const lines: Line[] = [
    { role: 'reasoning', text: 'plan' },
    { role: 'assistant', text: 'ok' },
  ]
  expect(liveStreamIndex(lines, true)).toBe(1)
})
