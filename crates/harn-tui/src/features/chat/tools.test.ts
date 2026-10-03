import { expect, test } from 'bun:test'

import { formatToolTime, toolDetail } from './tools'

test('tool detail selects a safe field and hides file text', () => {
  expect(toolDetail('{"path":"note.txt","content":"secret body"}')).toBe('note.txt')
})

test('tool time uses a compact unit', () => {
  expect(formatToolTime(84)).toBe('84ms')
  expect(formatToolTime(1_200)).toBe('1.2s')
  expect(formatToolTime(12_000)).toBe('12s')
})
