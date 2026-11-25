import { appendFileSync, chmodSync, mkdirSync, renameSync, statSync, unlinkSync } from 'node:fs'
import path from 'node:path'

import { harnHome } from './home'

const LEVELS = ['error', 'warn', 'info', 'debug'] as const

export type Level = (typeof LEVELS)[number]

const RANK: Record<Level, number> = {
  error: 0,
  warn: 1,
  info: 2,
  debug: 3,
}

const ALLOWED = ['url', 'commandId', 'conversationId', 'kind', 'error'] as const

type Fields = Partial<Record<(typeof ALLOWED)[number], string>>

const MAX_LOG_BYTES = 1024 * 1024
const MAX_LOG_ROTATIONS = 3

let minRank = RANK.info
let filePath: string | null = null
let reportedOpenFailure = false

/** Open the log file. A failure writes one stderr line and the TUI still starts. */
export function openLog(env: NodeJS.ProcessEnv = process.env): void {
  minRank = RANK[parseLevel(env.HARN_TUI_LOG)]
  const target = logFilePath(env)
  try {
    const home = harnHome(env)
    const dir = path.dirname(target)
    mkdirSync(home, { recursive: true, mode: 0o700 })
    chmodSync(home, 0o700)
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    chmodSync(dir, 0o700)
    appendFileSync(target, '', { mode: 0o600 })
    chmodSync(target, 0o600)
    filePath = target
  } catch {
    filePath = null
    if (!reportedOpenFailure) {
      reportedOpenFailure = true
      process.stderr.write('log file unavailable\n')
    }
  }
}

export function error(message: string, fields?: Fields): void {
  write('error', message, fields)
}

export function warn(message: string, fields?: Fields): void {
  write('warn', message, fields)
}

export function info(message: string, fields?: Fields): void {
  write('info', message, fields)
}

export function debug(message: string, fields?: Fields): void {
  write('debug', message, fields)
}

export function debugEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  return parseLevel(env.HARN_TUI_LOG) === 'debug'
}

/** One log line. Unknown fields, including a prompt, are dropped. */
export function formatLine(
  level: Level,
  message: string,
  fields: Record<string, string> = {},
): string {
  const parts = [`${new Date().toISOString()} ${level} ${safe(message)}`]
  for (const key of ALLOWED) {
    const value = fields[key]
    if (value) parts.push(`${key}=${safe(value)}`)
  }
  return `${parts.join(' ')}\n`
}

export function logFilePath(env: NodeJS.ProcessEnv = process.env): string {
  return path.join(harnHome(env), 'logs', 'tui.log')
}

function write(level: Level, message: string, fields?: Fields): void {
  if (RANK[level] > minRank || !filePath) return
  const record: Record<string, string> = {}
  if (fields) {
    for (const key of ALLOWED) {
      const value = fields[key]
      if (value) record[key] = value
    }
  }
  try {
    rotate(filePath)
    appendFileSync(filePath, formatLine(level, message, record), { mode: 0o600 })
    chmodSync(filePath, 0o600)
  } catch {
    filePath = null
  }
}

function rotate(file: string): void {
  let size = 0
  try {
    size = statSync(file).size
  } catch {
    return
  }
  if (size < MAX_LOG_BYTES) return
  const oldest = `${file}.${MAX_LOG_ROTATIONS}`
  try {
    unlinkSync(oldest)
  } catch {
    // The oldest file is already gone.
  }
  for (let index = MAX_LOG_ROTATIONS - 1; index >= 1; index -= 1) {
    try {
      renameSync(`${file}.${index}`, `${file}.${index + 1}`)
    } catch {
      // That generation does not exist yet.
    }
  }
  try {
    renameSync(file, `${file}.1`)
  } catch {
    // The next append creates a new file.
  }
}

function parseLevel(raw: string | undefined): Level {
  const level = raw?.trim().toLowerCase()
  if (level === 'error' || level === 'warn' || level === 'info' || level === 'debug') return level
  return 'info'
}

function safe(value: string): string {
  const cleaned = redactSecrets(value)
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .trim()
  return cleaned.length > 160 ? cleaned.slice(0, 160) : cleaned
}

function redactSecrets(value: string): string {
  return value
    .replace(/bearer\s+\S+/gi, 'bearer [redacted]')
    .replace(/\b(?:sk|rk|pk)-[A-Za-z0-9_-]{8,}\b/g, '[redacted]')
    .replace(
      /\b(api[_-]?key|token|password|secret|authorization)\b\s*[:=]\s*\S+/gi,
      '$1=[redacted]',
    )
}
