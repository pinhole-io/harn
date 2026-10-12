import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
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
