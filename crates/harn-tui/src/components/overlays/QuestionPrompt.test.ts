import { expect, test } from 'bun:test'

import { questionPromptLayout } from './QuestionPrompt'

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
