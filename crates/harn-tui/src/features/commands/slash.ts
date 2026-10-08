import { lstatSync, readdirSync, readFileSync } from 'node:fs'
import path from 'node:path'

import { harnHome } from '../../platform/home'

const MAX_FILE_BYTES = 64 * 1024
const MAX_SKILLS = 64
const MIN_PANEL_HEIGHT = 7

export type SlashSkill = {
  id: string
  description: string
  body: string
}

export type SlashItem = {
  id: string
  group: 'Commands' | 'Skills'
  description: string
  kind:
    | 'help'
    | 'config'
    | 'conversations'
    | 'clear'
    | 'new'
    | 'compact'
    | 'fork'
    | 'branch'
    | 'tree'
    | 'skill'
}

export type SlashRun =
  | { kind: 'prompt' }
  | { kind: 'empty' }
  | { kind: 'help' }
  | { kind: 'config' }
  | { kind: 'conversations' }
  | { kind: 'clear' }
  | { kind: 'new' }
  | { kind: 'compact'; instructions: string }
  | { kind: 'fork' }
  | { kind: 'branch' }
  | { kind: 'tree' }
  | { kind: 'skill'; display: string; submitted: string }
  | { kind: 'unknown' }

const COMMANDS: readonly SlashItem[] = [
  { id: 'help', group: 'Commands', description: 'list commands and skills', kind: 'help' },
  { id: 'config', group: 'Commands', description: 'open the command palette', kind: 'config' },
  {
    id: 'conversations',
    group: 'Commands',
    description: 'switch conversation',
    kind: 'conversations',
  },
  {
    id: 'clear',
    group: 'Commands',
    description: 'delete all visible conversations',
    kind: 'clear',
  },
  { id: 'new', group: 'Commands', description: 'start a new conversation', kind: 'new' },
  { id: 'compact', group: 'Commands', description: 'summarize older messages', kind: 'compact' },
  {
    id: 'fork',
    group: 'Commands',
    description: 'copy this path to a new conversation',
    kind: 'fork',
  },
  {
    id: 'clone',
    group: 'Commands',
    description: 'clone this path to a new conversation',
    kind: 'fork',
  },
  {
    id: 'branch',
    group: 'Commands',
    description: 'continue from an earlier message',
    kind: 'branch',
  },
  {
    id: 'tree',
    group: 'Commands',
    description: 'navigate the conversation tree',
    kind: 'tree',
  },
]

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

/** The text after `/` when the draft is only a slash token. `null` when the panel stays closed. */
export function slashQuery(draft: string): string | null {
  const match = /^\/(\S*)$/.exec(draft)
  if (!match) return null
  return match[1] ?? ''
}

function commands(sessionsEnabled: boolean): readonly SlashItem[] {
  if (sessionsEnabled) return COMMANDS
  return COMMANDS.filter(
    (item) =>
      item.kind !== 'conversations' &&
      item.kind !== 'clear' &&
      item.kind !== 'new' &&
      item.kind !== 'compact' &&
      item.kind !== 'fork' &&
      item.kind !== 'branch' &&
      item.kind !== 'tree',
  )
}

export function slashItems(
  skills: readonly SlashSkill[],
  query: string,
  sessionsEnabled = true,
): SlashItem[] {
  const needle = query.trim().toLowerCase()
  const rows: SlashItem[] = [
    ...commands(sessionsEnabled),
    ...skills.map((skill) => ({
      id: skill.id,
      group: 'Skills' as const,
      description: skill.description,
      kind: 'skill' as const,
    })),
  ]
  if (!needle) return rows
  return rows.filter((item) => {
    const id = item.id.toLowerCase()
    return id.startsWith(needle) || id.includes(needle)
  })
}

export function helpText(skills: readonly SlashSkill[], sessionsEnabled = true): string {
  const lines = ['Commands']
  for (const command of commands(sessionsEnabled)) {
    lines.push(`/${command.id}  ${command.description}`)
  }
  lines.push('', 'Skills')
  if (skills.length === 0) lines.push('No skills')
  else {
    for (const skill of skills) lines.push(`/${skill.id}  ${skill.description}`)
  }
  return lines.join('\n')
}

export function slashPanelHeight(rows: number, composerRows: number): number {
  if (rows <= 0) return 0
  const target = Math.max(Math.floor(rows * 0.2), MIN_PANEL_HEIGHT)
  const room = Math.max(0, rows - Math.max(0, composerRows))
  return Math.min(target, room)
}

/** The panel covers the terminal width. */
export function slashPanelWidth(columns: number): { width: number; left: number } {
  if (columns <= 0) return { width: 0, left: 0 }
  return { width: columns, left: 0 }
}

/** One step of the open animation. A few frames reach the target. */
export function slideHeight(current: number, target: number): number {
  if (current === target) return target
  const delta = target - current
  const step = Math.max(1, Math.ceil(Math.abs(delta) * 0.35))
  const move = Math.min(Math.abs(delta), step)
  return current + (delta > 0 ? move : -move)
}

export function resolveSlash(
  text: string,
  skills: readonly SlashSkill[],
  sessionsEnabled = true,
): SlashRun {
  const trimmed = text.trim()
  if (!trimmed.startsWith('/')) return { kind: 'prompt' }
  const rest = trimmed.slice(1).trim()
  if (!rest) return { kind: 'empty' }
  const space = rest.indexOf(' ')
  const id = (space < 0 ? rest : rest.slice(0, space)).toLowerCase()
  const args = space < 0 ? '' : rest.slice(space + 1).trim()
  const command = commands(sessionsEnabled).find((item) => item.id === id)
  if (command) {
    if (command.kind === 'skill') return { kind: 'unknown' }
    if (command.kind === 'compact') return { kind: 'compact', instructions: args }
    return { kind: command.kind }
  }
  const skill = skills.find((item) => item.id === id)
  if (!skill) return { kind: 'unknown' }
  const display = args ? `/${skill.id} ${args}` : `/${skill.id}`
  return { kind: 'skill', display, submitted: skillPrompt(skill, args) }
}

/** The composer text after a row is chosen. The space leaves room for a message. */
export function slashChoice(item: SlashItem): string {
  return `/${item.id} `
}

/** True after a row is chosen and before Enter runs it. */
export function slashPending(draft: string): boolean {
  return /^\/\S+\s/.test(draft)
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

function skillPrompt(skill: SlashSkill, args: string): string {
  const extra = args.trim()
  const body = skill.body.trim()
  return extra ? `${body}\n\n${extra}` : body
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
