import { expect, test } from 'bun:test'

import { formatToolTime, toolDetail, toolPresentation } from './tools'

test('tool detail selects a safe field and hides file text', () => {
  expect(toolDetail('{"path":"note.txt","content":"secret body"}')).toBe('note.txt')
})

test('apply_patch detail lists paths and keeps the diff body', () => {
  const patch =
    '*** Begin Patch\n*** Update File: note.txt\n@@\n-hello\n+there\n*** End Patch\n'
  const view = toolPresentation('apply_patch', JSON.stringify({ patch }))
  expect(view.detail).toBe('note.txt')
  expect(view.diff).toContain('*** Update File: note.txt')
  expect(view.diff).toContain('-hello')
  expect(view.diff).toContain('+there')
})

test('plan detail shows the action, id, and title', () => {
  const view = toolPresentation(
    'plan',
    JSON.stringify({
      action: 'commit',
      plan_id: 'AB12CD34',
      title: 'Close the session hole',
      overview: 'secret body that stays off the line',
    }),
  )
  expect(view.detail).toBe('commit AB12CD34 Close the session hole')
  expect(view.detail).not.toContain('secret')
})

test('tool time uses a compact unit', () => {
  expect(formatToolTime(84)).toBe('84ms')
  expect(formatToolTime(1_200)).toBe('1.2s')
  expect(formatToolTime(12_000)).toBe('12s')
})
