import { readdirSync, readFileSync, statSync } from 'node:fs'
import path from 'node:path'

import { harnHome } from '../../platform/home'
import type { SlashSkill } from './types'

const MAX_FILE_BYTES = 64 * 1024
const MAX_SKILLS = 64

/**
 * Built-in skill bodies.
 * Empty until a catalog is shipped. `loadSkills` still applies this list first.
 */
export const BUILTIN_SKILLS: readonly SlashSkill[] = []

export function skillsDir(env: NodeJS.ProcessEnv = process.env): string {
  return path.join(harnHome(env), 'skills')
}

export function loadSkills(
  env: NodeJS.ProcessEnv = process.env,
  builtins: readonly SlashSkill[] = BUILTIN_SKILLS,
): SlashSkill[] {
  const byId = new Map<string, SlashSkill>()
  for (const skill of builtins) {
    const parsed = acceptSkill(skill.id, skill.description, skill.body)
    if (parsed) byId.set(parsed.id, parsed)
  }
  let entries: { name: string; isDirectory: () => boolean }[]
  try {
    entries = readdirSync(skillsDir(env), { withFileTypes: true })
  } catch {
    return [...byId.values()]
  }
  for (const entry of entries) {
    if (byId.size >= MAX_SKILLS && !byId.has(entry.name.toLowerCase())) continue
    if (!entry.isDirectory() || !validSkillId(entry.name)) continue
    const file = path.join(skillsDir(env), entry.name, 'SKILL.md')
    const text = readSkillFile(file)
    if (text === null) continue
    const parsed = parseSkillFile(entry.name.toLowerCase(), text)
    if (!parsed) continue
    byId.set(parsed.id, parsed)
  }
  return [...byId.values()].sort((a, b) => a.id.localeCompare(b.id))
}

function acceptSkill(id: string, description: string, body: string): SlashSkill | null {
  const name = id.trim().toLowerCase()
  const text = body.trim()
  if (!validSkillId(name) || text.length === 0) return null
  return { id: name, description: description.trim(), body: text }
}

function validSkillId(value: string): boolean {
  return /^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$/.test(value)
}

function readSkillFile(file: string): string | null {
  try {
    const meta = statSync(file)
    if (!meta.isFile() || meta.size > MAX_FILE_BYTES || meta.size === 0) return null
    return readFileSync(file, 'utf8')
  } catch {
    return null
  }
}

function parseSkillFile(id: string, text: string): SlashSkill | null {
  const match = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/.exec(text)
  if (!match) return acceptSkill(id, '', text)
  const description = frontField(match[1] ?? '', 'description')
  return acceptSkill(id, description, match[2] ?? '')
}

function frontField(block: string, key: string): string {
  const prefix = `${key}:`
  for (const line of block.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed.toLowerCase().startsWith(prefix)) continue
    return trimmed.slice(prefix.length).trim()
  }
  return ''
}
