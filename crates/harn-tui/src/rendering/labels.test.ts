import { expect, test } from 'bun:test'

import {
  composerHint,
  composerPlaceholder,
  composerSize,
  composerStatus,
  contextFillPercent,
  contextWindowTokens,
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
  expect(contextWindowTokens('openrouter:deepseek/deepseek-v4.1-flash')).toBe(64_000)
  expect(contextWindowTokens('openrouter:deepseek/deepseek-v4.1-flash', 1_048_576)).toBe(
    1_048_576,
  )
  expect(contextWindowTokens('openai:gpt-6-luna')).toBe(128_000)
  expect(contextFillPercent(53_000, 'openrouter:deepseek/deepseek-v4.1-flash')).toBe(83)
  expect(contextFillPercent(9_300, 'openrouter:deepseek/deepseek-v4.1-flash', 1_048_576)).toBe(1)
  expect(
    contextFillPercent(9_300, 'openrouter:deepseek/deepseek-v4.1-flash', null, 'pending'),
  ).toBeUndefined()
  expect(meterLabel(undefined, undefined, undefined, null, 'pending')).toBe('0 / ?')
  expect(meterLabel(9_300, 0, 'openrouter:deepseek/deepseek-v4.1-flash', null, 'pending')).toBe(
    '9.3k / ?',
  )
  expect(meterLabel(undefined, undefined)).toBe('0 / 64k')
  expect(meterLabel(12_400, 8_200, 'openai:gpt-6-luna', null, 'failed')).toBe('12k / 128k 10%')
  expect(meterLabel(53_000, 50_000, 'openrouter:deepseek/deepseek-v4.1-flash', null, 'ready')).toBe(
    '53k / 64k 83%',
  )
  expect(meterLabel(9_300, 0, 'openrouter:deepseek/deepseek-v4.1-flash', 1_048_576, 'ready')).toBe(
    '9.3k / 1.0M 1%',
  )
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
