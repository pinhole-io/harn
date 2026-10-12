import path from 'node:path'

import type { MentionQuery, MentionRow } from './types'

const MAX_RESULTS = 20

type ScoredPath = {
  path: string
  nameHit: boolean
  starts: boolean
  position: number
  folder: boolean
}

export function activeMention(text: string, cursor: number): MentionQuery | null {
  const position = Math.max(0, Math.min(cursor, text.length))
  let index = position - 1
  while (index >= 0 && !/\s/.test(text.charAt(index))) index -= 1
  const start = index + 1
  if (text[start] !== '@') return null
  if (start > 0 && !/\s/.test(text.charAt(start - 1))) return null
  let end = start + 1
  while (end < text.length && !/\s/.test(text.charAt(end))) end += 1
  if (position < start + 1 || position > end) return null
  return { start, end, query: text.slice(start + 1, position) }
}

export function insertMention(
  text: string,
  mention: MentionQuery,
  filePath: string,
): { text: string; cursor: number } {
  const rest = text.slice(mention.end)
  const spacer = rest.startsWith(' ') || rest.startsWith('\n') ? '' : ' '
  const token = `@${filePath}${spacer}`
  return {
    text: `${text.slice(0, mention.start)}${token}${rest}`,
    cursor: mention.start + token.length,
  }
}

export function filterMentions(query: string, index: readonly string[]): MentionRow[] {
  const needle = query.trim().toLowerCase()
  const scored: ScoredPath[] = []
  for (const filePath of index) {
    const lower = filePath.toLowerCase()
    const position = needle ? lower.indexOf(needle) : 0
    if (position < 0) continue
    const folder = filePath.endsWith('/')
    const name = baseName(filePath)
    scored.push({
      path: filePath,
      nameHit: needle ? name.toLowerCase().includes(needle) : false,
      starts: needle ? lower.startsWith(needle) : false,
      position,
      folder,
    })
  }
  scored.sort((a, b) => {
    if (a.starts !== b.starts) return a.starts ? -1 : 1
    if (a.nameHit !== b.nameHit) return a.nameHit ? -1 : 1
    if (a.position !== b.position) return a.position - b.position
    if (a.folder !== b.folder) return a.folder ? 1 : -1
    if (a.path.length !== b.path.length) return a.path.length - b.path.length
    return a.path.localeCompare(b.path)
  })
  return scored.slice(0, MAX_RESULTS).map((item) => mentionRow(item.path))
}

function mentionRow(filePath: string): MentionRow {
  const folder = filePath.endsWith('/')
  const name = baseName(filePath)
  const parent = path.posix.dirname(filePath.replace(/\/$/, ''))
  const kind = folder ? 'Folder' : 'File'
  const where = parent === '.' ? '' : parent
  return {
    id: filePath,
    group: 'Files',
    label: name,
    description: where ? `${where}  ${kind}` : kind,
    kind,
  }
}

function baseName(filePath: string): string {
  const trimmed = filePath.replace(/\/$/, '')
  const slash = trimmed.lastIndexOf('/')
  return slash < 0 ? trimmed : trimmed.slice(slash + 1)
}
