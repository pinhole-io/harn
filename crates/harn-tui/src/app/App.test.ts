import { expect, test } from 'bun:test'

import { isTurnCancelKey } from './App'

test('escape keys cancel an active turn', () => {
  expect(isTurnCancelKey('escape')).toBe(true)
  expect(isTurnCancelKey('esc')).toBe(true)
  expect(isTurnCancelKey('enter')).toBe(false)
})
