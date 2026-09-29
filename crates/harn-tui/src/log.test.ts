import { expect, test } from 'bun:test'

import { debugEnabled } from './log'

test('debug mode is the debug log level', () => {
  expect(debugEnabled({})).toBe(false)
  expect(debugEnabled({ HARN_TUI_LOG: 'info' })).toBe(false)
  expect(debugEnabled({ HARN_TUI_LOG: 'debug' })).toBe(true)
  expect(debugEnabled({ HARN_TUI_LOG: ' DEBUG ' })).toBe(true)
})
