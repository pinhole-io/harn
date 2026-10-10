import { afterEach, expect, test } from 'bun:test'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import {
  conversationPath,
  readConversationFocus,
  writeConversationFocus,
} from './conversation'

const roots: string[] = []

afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true })
  }
})

function envHome(): NodeJS.ProcessEnv {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-focus-'))
  roots.push(root)
  return { ...process.env, HARN_HOME: root }
}

test('conversation focus round-trips per workspace', () => {
  const env = envHome()
  expect(readConversationFocus(env)).toBeNull()
  writeConversationFocus(
    { workspace: '/work/a', conversationId: 'conv-1' },
    env,
  )
  expect(readConversationFocus(env)).toEqual({
    workspace: '/work/a',
    conversationId: 'conv-1',
  })
  expect(conversationPath(env).endsWith('conversation.json')).toBe(true)
})
