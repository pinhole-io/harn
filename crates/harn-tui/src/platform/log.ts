import { appendFileSync, mkdirSync } from 'node:fs'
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

let minRank = RANK.info
let filePath: string | null = null
let reportedOpenFailure = false

/** Open the log file. A failure writes one stderr line and the TUI still starts. */
export function openLog(env: NodeJS.ProcessEnv = process.env): void {
  minRank = RANK[parseLevel(env.HARN_TUI_LOG)]
  const target = logFilePath(env)
  try {
    mkdirSync(path.dirname(target), { recursive: true })
    appendFileSync(target, '')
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
    appendFileSync(filePath, formatLine(level, message, record))
  } catch {
    filePath = null
  }
}

function parseLevel(raw: string | undefined): Level {
  const level = raw?.trim().toLowerCase()
  if (level === 'error' || level === 'warn' || level === 'info' || level === 'debug') return level
  return 'info'
}

function safe(value: string): string {
  const cleaned = value.replace(/[\u0000-\u001f\u007f]/g, ' ').trim()
  return cleaned.length > 160 ? cleaned.slice(0, 160) : cleaned
}
