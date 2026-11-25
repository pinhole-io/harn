import { readFileSync } from 'node:fs'
import path from 'node:path'

import { harnHome } from '../platform/home'
import { ClientError } from './errors'

/** Bearer token from `$HARN_HOME/server.token`. The value is never logged. */
export function readServerToken(env: NodeJS.ProcessEnv = process.env): string {
  let text: string
  try {
    text = readFileSync(path.join(harnHome(env), 'server.token'), 'utf8')
  } catch {
    throw new ClientError('server token is missing')
  }
  const token = text.trim()
  if (!token) throw new ClientError('server token is missing')
  return token
}

export function authorizationHeader(env: NodeJS.ProcessEnv = process.env): string {
  return `Bearer ${readServerToken(env)}`
}
