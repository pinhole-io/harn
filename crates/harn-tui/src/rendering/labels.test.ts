import { expect, test } from 'bun:test'

import {
  composerHint,
  composerPlaceholder,
  composerSize,
  composerStatus,
  fpsLabel,
  meterLabel,
  modelTitle,
  TOKEN_LABEL,
} from './labels'

test('the frame rate label rounds to a whole number', () => {
  expect(fpsLabel(0)).toBe('0 fps')
  expect(fpsLabel(59.6)).toBe('60 fps')
  expect(fpsLabel(-4)).toBe('0 fps')
  expect(fpsLabel(Number.NaN)).toBe('0 fps')
})

test('the composer labels stay static', () => {
  expect(modelTitle('')).toBe('model · none · Tab')
  expect(modelTitle('openai:gpt-6-luna', 'high')).toBe('openai:gpt-6-luna · high · Tab')
  expect(modelTitle('openai:gpt-6-luna', 'high', 'agent running · Ctrl+A')).toBe(
    'openai:gpt-6-luna · high · Tab · agent running · Ctrl+A',
  )
  expect(TOKEN_LABEL).toBe('0 tokens')
  expect(meterLabel(undefined, undefined)).toBe('0 tokens')
  expect(meterLabel(12_400, 8_200)).toBe('12k tokens 66%')
  expect(meterLabel(1_500, 0)).toBe('1.5k tokens')
  expect(composerPlaceholder(false)).toBe('Accepting all tool requests...')
  expect(composerPlaceholder(true)).toBe('Working...')
  expect(composerHint(false)).toBe('Enter send · Shift+Enter newline')
  expect(composerHint(true)).toBe('Ctrl-C exit')
  expect(composerStatus('connected')).toBe('Ctrl+. open config  connected')
})

test('the composer starts at one line and stops at three', () => {
  expect(composerSize('')).toEqual({ box: 3, content: 1 })
  expect(composerSize('hello')).toEqual({ box: 3, content: 1 })
  expect(composerSize('one\ntwo')).toEqual({ box: 4, content: 2 })
  expect(composerSize('one\ntwo\nthree\nfour')).toEqual({ box: 5, content: 3 })
})
