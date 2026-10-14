import { expect, test } from 'bun:test'

import { reasoningChoices, reasoningForModel } from './reasoning'

test('published levels drive the picker', () => {
  const levels = ['none', 'low', 'medium', 'high', 'max']
  expect(reasoningChoices(levels)).toEqual(['none', 'low', 'medium', 'high', 'max'])
  expect(reasoningForModel(levels, 'high')).toBe('high')
  expect(reasoningForModel(levels, 'minimal')).toBe('none')
  expect(reasoningForModel(levels, 'xhigh')).toBe('high')
})

test('gpt-6 levels stop at xhigh', () => {
  const levels = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh'] as const
  expect(reasoningChoices(levels)).toEqual([...levels])
  expect(reasoningForModel(levels, 'max')).toBe('xhigh')
  expect(reasoningForModel(levels, 'HIGH')).toBe('high')
})

test('an empty list keeps every level', () => {
  expect(reasoningChoices([])).toEqual([
    'none',
    'minimal',
    'low',
    'medium',
    'high',
    'xhigh',
    'max',
  ])
  expect(reasoningForModel([], 'none')).toBe('none')
})
