import { chmodSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import path from 'node:path'

import { harnHome } from '../platform/home'

const FILE_NAME = 'conversation.json'
const MAX_FILE_BYTES = 16 * 1024

export type ConversationFocus = {
  workspace: string
  conversationId: string
}

export function conversationPath(env: NodeJS.ProcessEnv = process.env): string {
  return path.join(harnHome(env), FILE_NAME)
}

/** Last focused conversation for a workspace. Bad or missing files mean none. */
export function readConversationFocus(env: NodeJS.ProcessEnv = process.env): ConversationFocus | null {
  const file = conversationPath(env)
  let text: string
  try {
    const meta = statSync(file)
    if (!meta.isFile() || meta.size > MAX_FILE_BYTES) return null
    text = readFileSync(file, 'utf8')
  } catch {
    return null
  }
  let body: unknown
  try {
    body = JSON.parse(text)
  } catch {
    return null
  }
  if (!body || typeof body !== 'object' || Array.isArray(body)) return null
  const record = body as { workspace?: unknown; conversationId?: unknown }
  const workspace = typeof record.workspace === 'string' ? record.workspace.trim() : ''
  const conversationId =
    typeof record.conversationId === 'string' ? record.conversationId.trim() : ''
  if (!workspace || !conversationId) return null
  return { workspace, conversationId }
}

/** Remember the focused conversation for the next TUI start. */
export function writeConversationFocus(
  focus: ConversationFocus,
  env: NodeJS.ProcessEnv = process.env,
): void {
  const workspace = focus.workspace.trim()
  const conversationId = focus.conversationId.trim()
  if (!workspace || !conversationId) {
    throw new Error('conversation focus not saved')
  }
  const home = harnHome(env)
  const file = path.join(home, FILE_NAME)
  mkdirSync(home, { recursive: true, mode: 0o700 })
  chmodSync(home, 0o700)
  writeFileSync(file, `${JSON.stringify({ workspace, conversationId }, null, 2)}\n`, {
    mode: 0o600,
  })
  chmodSync(file, 0o600)
}
