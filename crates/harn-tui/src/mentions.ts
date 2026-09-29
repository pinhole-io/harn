import { readdirSync } from 'node:fs'
import path from 'node:path'

const MAX_DEPTH = 8
const MAX_PATHS = 4_000
const MAX_RESULTS = 20

const SKIP_DIRS = new Set([
  '.git',
  'node_modules',
  'target',
  '.venv',
  'venv',
  '__pycache__',
  'dist',
  'build',
  '.tox',
  '.mypy_cache',
  '.pytest_cache',
  'vendor',
])

export type MentionQuery = {
  start: number
  end: number
  query: string
}

export type MentionRow = {
  id: string
  group: 'Files'
  label: string
  description: string
  kind: 'File' | 'Folder'
}

type ScoredPath = {
  path: string
  nameHit: boolean
  starts: boolean
  position: number
  folder: boolean
}

let cachedRoot = ''
let cachedPaths: string[] | null = null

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

/** Walk one server directory. An empty root waits until `/v1/info` reports it. */
export function loadMentionIndex(root: string): string[] {
  const trimmed = root.trim()
  if (!trimmed) return []
  if (cachedPaths && cachedRoot === trimmed) return cachedPaths
  cachedRoot = trimmed
  cachedPaths = indexWorkspace(trimmed)
  return cachedPaths
}

export function indexWorkspace(root: string): string[] {
  const out: string[] = []
  const queue: { dir: string; depth: number }[] = [{ dir: root, depth: 0 }]
  while (queue.length > 0 && out.length < MAX_PATHS) {
    const next = queue.shift()
    if (!next) break
    let entries: {
      name: string
      isSymbolicLink: () => boolean
      isDirectory: () => boolean
      isFile: () => boolean
    }[]
    try {
      entries = readdirSync(next.dir, { withFileTypes: true })
    } catch {
      continue
    }
    entries.sort((a, b) => a.name.localeCompare(b.name))
    for (const entry of entries) {
      if (out.length >= MAX_PATHS) break
      if (entry.isSymbolicLink() || SKIP_DIRS.has(entry.name)) continue
      const relative = path
        .relative(root, path.join(next.dir, entry.name))
        .split(path.sep)
        .join('/')
      if (!relative || relative.startsWith('..')) continue
      if (entry.isDirectory()) {
        out.push(`${relative}/`)
        if (next.depth + 1 < MAX_DEPTH)
          queue.push({ dir: path.join(next.dir, entry.name), depth: next.depth + 1 })
        continue
      }
      if (!entry.isFile()) continue
      out.push(relative)
    }
  }
  return out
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
