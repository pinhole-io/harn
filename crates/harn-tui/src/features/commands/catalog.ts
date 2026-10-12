import type { SlashItem, SlashRun, SlashSkill } from './types'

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

function skillPrompt(skill: SlashSkill, args: string): string {
  const extra = args.trim()
  const body = skill.body.trim()
  return extra ? `${body}\n\n${extra}` : body
}
