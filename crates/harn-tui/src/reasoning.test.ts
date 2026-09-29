import { expect, test } from 'bun:test'

import { reasoningChoices, reasoningForModel } from './reasoning'

test('deepseek keeps its own levels', () => {
  const model = 'openrouter:deepseek/deepseek-v4.1-flash'
  expect(reasoningChoices(model)).toEqual(['none', 'low', 'medium', 'high', 'max'])
  expect(reasoningForModel(model, 'high')).toBe('high')
  expect(reasoningForModel(model, 'minimal')).toBe('none')
  expect(reasoningForModel(model, 'xhigh')).toBe('high')
})

test('an unknown model keeps every level', () => {
  expect(reasoningChoices('openai:gpt-6-luna')).toEqual([
    'none',
    'minimal',
    'low',
    'medium',
    'high',
    'xhigh',
    'max',
  ])
  expect(reasoningForModel('openai:gpt-6-luna', 'HIGH')).toBe('high')
  expect(reasoningForModel('openai:o3', 'none')).toBe('low')
})
