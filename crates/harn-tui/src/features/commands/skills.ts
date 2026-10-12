import { lstatSync, readdirSync, readFileSync } from 'node:fs'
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

/** Project skills. Empty when the workspace is unknown. */
export function projectSkillsDir(workspace: string): string {
  const root = workspace.trim()
  if (!root) return ''
  return path.join(root, '.harn', 'skills')
}

/**
 * Built-ins, then `$HARN_HOME/skills`, then `<workspace>/.harn/skills`.
 * A later file with the same id replaces the earlier one.
 */
export function loadSkills(
  env: NodeJS.ProcessEnv = process.env,
  builtins: readonly SlashSkill[] = BUILTIN_SKILLS,
  workspace = '',
): SlashSkill[] {
  const byId = new Map<string, SlashSkill>()
  for (const skill of builtins) {
    const parsed = acceptSkill(skill.id, skill.description, skill.body)
    if (parsed) byId.set(parsed.id, parsed)
  }
  loadSkillDir(byId, skillsDir(env))
  const project = projectSkillsDir(workspace)
  if (project) loadSkillDir(byId, project)
  return [...byId.values()].sort((a, b) => a.id.localeCompare(b.id))
}

function loadSkillDir(byId: Map<string, SlashSkill>, dir: string): void {
  let entries: { name: string; isDirectory: () => boolean; isSymbolicLink: () => boolean }[]
  try {
    if (!lstatSync(dir).isDirectory()) return
    entries = readdirSync(dir, { withFileTypes: true })
  } catch {
    return
  }
  for (const entry of entries) {
    if (entry.isSymbolicLink()) continue
    const id = entry.name.toLowerCase()
    if (byId.size >= MAX_SKILLS && !byId.has(id)) continue
    if (!entry.isDirectory() || !validSkillId(id)) continue
    const file = findSkillFile(path.join(dir, entry.name))
    if (!file) continue
    const text = readSkillFile(file)
    if (text === null) continue
    const parsed = parseSkillFile(id, text)
    if (!parsed) continue
    byId.set(parsed.id, parsed)
  }
}

/** `SKILL.md` in any case. An exact `SKILL.md` wins when both exist. */
function findSkillFile(dir: string): string | null {
  let entries: { name: string; isFile: () => boolean; isSymbolicLink: () => boolean }[]
  try {
    entries = readdirSync(dir, { withFileTypes: true })
  } catch {
    return null
  }
  let match = ''
  for (const entry of entries) {
    if (entry.isSymbolicLink() || !entry.isFile()) continue
    if (entry.name === 'SKILL.md') return path.join(dir, entry.name)
    if (entry.name.toLowerCase() === 'skill.md') match = entry.name
  }
  return match ? path.join(dir, match) : null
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
    const meta = lstatSync(file)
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
