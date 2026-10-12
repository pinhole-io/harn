import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import { loadSkills } from './skills'
import type { SlashSkill } from './types'

const debugSkill: SlashSkill = {
  id: 'debug',
  description: 'Isolate bugs',
  body: 'Trace the bug.',
}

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
