import { expect, test } from 'bun:test'

import { debugEnabled, formatLine, logFilePath } from './log'

test('debug mode is the debug log level', () => {
  expect(debugEnabled({})).toBe(false)
  expect(debugEnabled({ HARN_TUI_LOG: 'info' })).toBe(false)
  expect(debugEnabled({ HARN_TUI_LOG: 'debug' })).toBe(true)
  expect(debugEnabled({ HARN_TUI_LOG: ' DEBUG ' })).toBe(true)
})

test('a prompt field is omitted', () => {
  const line = formatLine('info', 'submit', {
    commandId: 'c1',
    conversationId: 'conv-1',
    prompt: 'secret words',
  })
  expect(line.includes('commandId=c1')).toBe(true)
  expect(line.includes('conversationId=conv-1')).toBe(true)
  expect(line.includes('secret words')).toBe(false)
  expect(line.includes('prompt=')).toBe(false)
})

test('a bearer token is redacted', () => {
  const line = formatLine('warn', 'request failed', {
    error: 'Authorization: Bearer abcdef secret=hunter2',
  })
  expect(line.includes('abcdef')).toBe(false)
  expect(line.includes('hunter2')).toBe(false)
  expect(line.includes('[redacted]')).toBe(true)
})

test('the file lives under the harn home', () => {
  expect(logFilePath({ HARN_HOME: '/tmp/harn-home' })).toBe('/tmp/harn-home/logs/tui.log')
})
