import { expect, test } from 'bun:test'

import {
  composerHint,
  composerPlaceholder,
  composerSize,
  MODEL_LABEL,
  meterLabel,
  TOKEN_LABEL,
} from './labels'

test('the composer labels stay static', () => {
  expect(MODEL_LABEL).toBe('model · Ctrl+.')
  expect(TOKEN_LABEL).toBe('0 tokens')
  expect(meterLabel(undefined, undefined)).toBe('0 tokens')
  expect(meterLabel(12_400, 8_200)).toBe('12k tokens 66%')
  expect(meterLabel(1_500, 0)).toBe('1.5k tokens')
  expect(composerPlaceholder(false)).toBe('Accepting all tool requests...')
  expect(composerPlaceholder(true)).toBe('Working...')
  expect(composerHint(false)).toBe('Enter send · Shift+Enter newline')
  expect(composerHint(true)).toBe('Ctrl-C exit')
})

test('the composer starts at one line and stops at three', () => {
  expect(composerSize('')).toEqual({ box: 3, content: 1 })
  expect(composerSize('hello')).toEqual({ box: 3, content: 1 })
  expect(composerSize('one\ntwo')).toEqual({ box: 4, content: 2 })
  expect(composerSize('one\ntwo\nthree\nfour')).toEqual({ box: 5, content: 3 })
})
