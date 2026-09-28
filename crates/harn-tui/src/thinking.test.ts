import { expect, test } from 'bun:test'

import { thinkingFrame } from './thinking'

test('thinking cycles one, two, then three dots', () => {
  expect(thinkingFrame(0)).toBe('.')
  expect(thinkingFrame(1)).toBe('..')
  expect(thinkingFrame(2)).toBe('...')
  expect(thinkingFrame(3)).toBe('.')
})
