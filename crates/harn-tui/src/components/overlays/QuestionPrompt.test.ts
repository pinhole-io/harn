import { expect, test } from 'bun:test'

import { questionPromptLayout, visibleOptionRange } from './QuestionPrompt'

test('the question popup reserves every wrapped prompt row', () => {
  const layout = questionPromptLayout(
    {
      requestId: 'request-1',
      prompt:
        'The host Off mode executes arbitrary shell input without OS isolation. Do you want me to disable host shell execution and require sandbox-only hardened destructive-command detection?',
      kind: 'boolean',
      defaultValue: false,
    },
    { width: 80, height: 24 },
  )

  expect(layout.promptHeight).toBe(3)
  expect(layout.listHeight).toBe(2)
  expect(layout.height).toBe(9)
})

test('the question popup measures explicit lines and wide characters', () => {
  const wide = questionPromptLayout(
    {
      requestId: 'request-wide',
      prompt: '界'.repeat(20),
      kind: 'boolean',
      defaultValue: false,
    },
    { width: 14, height: 24 },
  )
  const multiline = questionPromptLayout(
    {
      requestId: 'request-lines',
      prompt: 'First line\nSecond line',
      kind: 'boolean',
      defaultValue: false,
    },
    { width: 80, height: 24 },
  )

  expect(wide.promptHeight).toBe(5)
  expect(multiline.promptHeight).toBe(2)
})

test('select options reserve wrapped rows instead of one truncated line', () => {
  const label =
    'Full rename including data layer (options rename + order-meta bulk update) plus back-compat reads.'
  const layout = questionPromptLayout(
    {
      requestId: 'rename',
      prompt: 'How far should the rename go on database-facing identifiers?',
      kind: 'select',
      options: [
        {
          value: 'code',
          label: 'Code/structural only – leave harn_* keys alone; zero data risk. Fastest and safest.',
        },
        { value: 'full', label },
        {
          value: 'except_oauth',
          label:
            'Rename data layer EXCEPT the OAuth client option key; migrate options, tables, and meta.',
        },
      ],
    },
    { width: 100, height: 40 },
  )

  expect(layout.optionHeights.length).toBe(3)
  expect(layout.optionHeights.every((rows) => rows >= 1)).toBe(true)
  expect(layout.optionHeights[1] ?? 0).toBeGreaterThan(1)
  expect(layout.end - layout.start).toBe(3)
  expect(layout.listHeight).toBeGreaterThanOrEqual(
    layout.optionHeights.reduce((sum, rows) => sum + rows, 0),
  )
})

test('visible option range keeps the active choice fully on screen', () => {
  expect(visibleOptionRange([3, 3, 3], 1, 4)).toEqual({ start: 1, end: 2 })
  expect(visibleOptionRange([2, 2, 2], 1, 6)).toEqual({ start: 0, end: 3 })
  expect(visibleOptionRange([2, 2, 2], 2, 4)).toEqual({ start: 1, end: 3 })
})
