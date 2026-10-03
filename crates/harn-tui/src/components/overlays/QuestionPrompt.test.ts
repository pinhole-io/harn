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
