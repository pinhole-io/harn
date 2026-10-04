import { expect, test } from 'bun:test'

import { activeOverlay, isTurnCancelKey } from './App'

test('escape keys cancel an active turn', () => {
  expect(isTurnCancelKey('escape')).toBe(true)
  expect(isTurnCancelKey('esc')).toBe(true)
  expect(isTurnCancelKey('enter')).toBe(false)
})

test('only the highest-priority overlay is active', () => {
  expect(
    activeOverlay({
      question: true,
      clear: true,
      branching: false,
      'branch-summary': false,
      branch: false,
      tree: false,
      conversations: true,
      plugins: true,
      models: true,
    }),
  ).toBe('question')
  expect(
    activeOverlay({
      question: false,
      clear: false,
      branching: false,
      'branch-summary': false,
      branch: false,
      tree: false,
      conversations: false,
      plugins: true,
      models: true,
    }),
  ).toBe('plugins')
})
