import { readdirSync } from 'node:fs'
import path from 'node:path'

const MAX_DEPTH = 8
const MAX_PATHS = 4_000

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

let cachedRoot = ''
let cachedPaths: string[] | null = null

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
