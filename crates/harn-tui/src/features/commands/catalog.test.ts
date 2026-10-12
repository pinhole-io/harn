import { expect, test } from 'bun:test'

import {
  helpText,
  resolveSlash,
  slashChoice,
  slashItems,
  slashPending,
  slashQuery,
} from './catalog'
import type { SlashSkill } from './types'

const debugSkill: SlashSkill = {
  id: 'debug',
  description: 'Isolate bugs',
  body: 'Trace the bug.',
}

test('a slash token opens the query', () => {
  expect(slashQuery('/')).toBe('')
  expect(slashQuery('/de')).toBe('de')
  expect(slashQuery('/debug the bug')).toBeNull()
  expect(slashQuery('hello')).toBeNull()
})

test('the filter keeps commands and matching skills', () => {
  const skills = [debugSkill, { id: 'dev-process', description: 'Workflow', body: 'Work.' }]
  expect(slashItems(skills, '').map((item) => item.id)).toEqual([
    'help',
    'config',
    'conversations',
    'clear',
    'new',
    'compact',
    'fork',
    'clone',
    'branch',
    'tree',
    'debug',
    'dev-process',
  ])
  expect(slashItems(skills, 'de').map((item) => item.id)).toEqual(['debug', 'dev-process'])
})

test('a chosen row waits in the composer', () => {
  expect(slashChoice({ id: 'debug', group: 'Skills', description: '', kind: 'skill' })).toBe(
    '/debug ',
  )
  expect(slashPending('/debug ')).toBe(true)
  expect(slashPending('/debug the bug')).toBe(true)
  expect(slashPending('/de')).toBe(false)
})

test('enter runs a command or a skill', () => {
  expect(resolveSlash('/config', [])).toEqual({ kind: 'config' })
  expect(resolveSlash('/conversations', [])).toEqual({ kind: 'conversations' })
  expect(resolveSlash('/clear', [])).toEqual({ kind: 'clear' })
  expect(resolveSlash('/compact keep the plan', [])).toEqual({
    kind: 'compact',
    instructions: 'keep the plan',
  })
  expect(resolveSlash('/fork', [])).toEqual({ kind: 'fork' })
  expect(resolveSlash('/clone', [])).toEqual({ kind: 'fork' })
  expect(resolveSlash('/branch', [])).toEqual({ kind: 'branch' })
  expect(resolveSlash('/tree', [])).toEqual({ kind: 'tree' })
  expect(resolveSlash('/help extra', [])).toEqual({ kind: 'help' })
  expect(resolveSlash('/', [])).toEqual({ kind: 'empty' })
  expect(resolveSlash('hello', [])).toEqual({ kind: 'prompt' })
  expect(resolveSlash('/debug the bug', [debugSkill])).toEqual({
    kind: 'skill',
    display: '/debug the bug',
    submitted: 'Trace the bug.\n\nthe bug',
  })
  expect(resolveSlash('/missing', [])).toEqual({ kind: 'unknown' })
})

test('help lists commands and an empty skill catalog', () => {
  expect(helpText([])).toContain('/config')
  expect(helpText([])).toContain('No skills')
})

test('session commands stay hidden when the plugin is disabled', () => {
  const ids = slashItems([], '', false).map((item) => item.id)
  expect(ids).not.toContain('new')
  expect(ids).not.toContain('conversations')
  expect(ids).not.toContain('clear')
  expect(ids).not.toContain('compact')
  expect(ids).not.toContain('fork')
  expect(ids).not.toContain('branch')
  expect(ids).not.toContain('clone')
  expect(ids).not.toContain('tree')
  expect(resolveSlash('/new', [], false)).toEqual({ kind: 'unknown' })
})
