import { expect, test } from 'bun:test'

import { parseArgs } from './args'

test('the default url is loopback', () => {
  expect(parseArgs([]).url).toBe('http://127.0.0.1:4097')
  expect(parseArgs(['--url', 'http://127.0.0.1:5000/']).url).toBe('http://127.0.0.1:5000')
})
