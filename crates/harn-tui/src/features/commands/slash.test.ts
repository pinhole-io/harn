import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import {
  helpText,
  loadSkills,
  resolveSlash,
  type SlashSkill,
  slashChoice,
  slashItems,
  slashPanelHeight,
  slashPanelWidth,
  slashPending,
  slashQuery,
  slideHeight,
} from './slash'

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

test('the panel stays inside the terminal', () => {
  expect(slashPanelHeight(40, 3)).toBe(8)
  expect(slashPanelHeight(25, 3)).toBe(7)
  expect(slashPanelHeight(10, 3)).toBe(7)
  expect(slashPanelHeight(0, 3)).toBe(0)
  expect(slashPanelWidth(100)).toEqual({ width: 100, left: 0 })
  expect(slashPanelWidth(20)).toEqual({ width: 20, left: 0 })
  expect(slashPanelWidth(0)).toEqual({ width: 0, left: 0 })
})

test('the slide reaches the target', () => {
  let height = 0
  for (let frame = 0; frame < 12; frame += 1) height = slideHeight(height, 32)
  expect(height).toBe(32)
  expect(slideHeight(32, 32)).toBe(32)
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

test('a user skill overrides a built-in id and a bad file is dropped', () => {
  const home = mkdtempSync(path.join(tmpdir(), 'harn-skills-'))
  const env = { HARN_HOME: home }
  const dir = path.join(home, 'skills', 'debug')
  mkdirSync(dir, { recursive: true })
  writeFileSync(
    path.join(dir, 'SKILL.md'),
    '---\nname: debug\ndescription: Local debug\n---\nLook here.\n',
  )
  mkdirSync(path.join(home, 'skills', 'notes'), { recursive: true })
  writeFileSync(path.join(home, 'skills', 'notes', 'SKILL.md'), '   ')
  writeFileSync(path.join(home, 'skills', 'Bad Name'), '')
  const skills = loadSkills(env, [
    debugSkill,
    { id: 'plan', description: 'Plan', body: 'Plan it.' },
  ])
  expect(skills.map((skill) => skill.id)).toEqual(['debug', 'plan'])
  expect(skills[0]?.description).toBe('Local debug')
  expect(skills[0]?.body).toBe('Look here.')
})

test('a project skill replaces a user skill and a symlink is dropped', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-project-skills-'))
  const home = path.join(root, 'home')
  const workspace = path.join(root, 'work')
  const env = { HARN_HOME: home }
  const userDebug = path.join(home, 'skills', 'debug')
  mkdirSync(userDebug, { recursive: true })
  writeFileSync(path.join(userDebug, 'SKILL.md'), 'User body.\n')
  const projectDebug = path.join(workspace, '.harn', 'skills', 'debug')
  mkdirSync(projectDebug, { recursive: true })
  writeFileSync(
    path.join(projectDebug, 'SKILL.md'),
    '---\ndescription: Project debug\n---\nProject body.\n',
  )
  const plan = path.join(workspace, '.harn', 'skills', 'plan')
  mkdirSync(plan, { recursive: true })
  writeFileSync(path.join(plan, 'SKILL.md'), 'Plan the work.\n')
  const outside = path.join(root, 'outside')
  mkdirSync(outside, { recursive: true })
  writeFileSync(path.join(outside, 'SKILL.md'), 'Secret.\n')
  symlinkSync(outside, path.join(workspace, '.harn', 'skills', 'secret'))
  const linkedFile = path.join(workspace, '.harn', 'skills', 'notes')
  mkdirSync(linkedFile, { recursive: true })
  symlinkSync(path.join(outside, 'SKILL.md'), path.join(linkedFile, 'SKILL.md'))
  const skills = loadSkills(env, [], workspace)
  expect(skills.map((skill) => skill.id)).toEqual(['debug', 'plan'])
  expect(skills[0]?.description).toBe('Project debug')
  expect(skills[0]?.body).toBe('Project body.')
  expect(skills.some((skill) => skill.body.includes('Secret'))).toBe(false)
})

test('a skill directory and file name match without case', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-skill-case-'))
  const workspace = path.join(root, 'work')
  const dir = path.join(workspace, '.harn', 'skills', 'STORY')
  mkdirSync(dir, { recursive: true })
  writeFileSync(path.join(dir, 'SKILL.MD'), 'Tell a story like a pirate\n')
  const skills = loadSkills({ HARN_HOME: path.join(root, 'home') }, [], workspace)
  expect(skills).toEqual([{ id: 'story', description: '', body: 'Tell a story like a pirate' }])
})

test('a missing user directory still loads project skills', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-project-only-'))
  const workspace = path.join(root, 'work')
  const dir = path.join(workspace, '.harn', 'skills', 'review')
  mkdirSync(dir, { recursive: true })
  writeFileSync(path.join(dir, 'SKILL.md'), 'Review the diff.\n')
  const skills = loadSkills({ HARN_HOME: path.join(root, 'missing-home') }, [], workspace)
  expect(skills).toEqual([{ id: 'review', description: '', body: 'Review the diff.' }])
})
