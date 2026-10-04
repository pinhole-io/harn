import { expect, test } from 'bun:test'

import { parseArgs } from './args'

test('the default url is loopback', () => {
  expect(parseArgs([]).url).toBe('http://127.0.0.1:4097')
  expect(parseArgs(['--url', 'http://127.0.0.1:5000/']).url).toBe('http://127.0.0.1:5000')
})

test('a conversation can use separate or joined syntax', () => {
  expect(parseArgs(['--conversation', '18f4a2']).conversation).toBe('18f4a2')
  expect(parseArgs(['--conversation=18f4a3']).conversation).toBe('18f4a3')
})

test('a conversation requires an id', () => {
  expect(() => parseArgs(['--conversation'])).toThrow('missing conversation')
  expect(() => parseArgs(['--conversation='])).toThrow('missing conversation')
})

test('unknown arguments are rejected', () => {
  expect(() => parseArgs(['--resume', '18f4a2'])).toThrow('unknown argument')
})
