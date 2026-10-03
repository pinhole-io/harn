import { chmodSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { validModelName } from '../features/models/models'
import { parseReasoningEffort } from '../features/models/reasoning'
import { harnHome } from '../platform/home'

const FILE_NAME = 'model.json'
const MAX_FILE_BYTES = 64 * 1024

export type Selection = {
  model?: string
  thinking?: string
}

export function selectionPath(env: NodeJS.ProcessEnv = process.env): string {
  return path.join(harnHome(env), FILE_NAME)
}

/** Saved model and thinking level. A missing or bad file means the server choice stays. */
export function readSelection(env: NodeJS.ProcessEnv = process.env): Selection | null {
  const file = selectionPath(env)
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
  const record = body as { model?: unknown; thinking?: unknown }
  const model =
    typeof record.model === 'string' && validModelName(record.model) ? record.model : undefined
  const thinking =
    typeof record.thinking === 'string' ? parseReasoningEffort(record.thinking) : undefined
  if (!model && !thinking) return null
  return { model, thinking }
}

/** Model the screen should keep. A saved model wins over the server default. */
export function keptModel(shown: string, saved: string | undefined, server: string): string {
  if (shown) return shown
  if (saved) return saved
  return server
}

/** Values to send when the screen and the server disagree. Empty means leave the server value. */
export function choiceToSend(
  shown: { model: string; thinking: string },
  server: { model: string; thinking: string },
): { model: string; thinking: string } {
  return {
    model: shown.model !== '' && shown.model !== server.model ? shown.model : '',
    thinking: shown.thinking !== '' && shown.thinking !== server.thinking ? shown.thinking : '',
  }
}

/** Save the model and the thinking level. Both must already be valid. */
export function writeSelection(
  selection: { model: string; thinking: string },
  env: NodeJS.ProcessEnv = process.env,
): void {
  const model = selection.model
  const thinking = parseReasoningEffort(selection.thinking)
  if (!validModelName(model) || !thinking) {
    throw new Error('model choice not saved')
  }
  const home = harnHome(env)
  const file = path.join(home, FILE_NAME)
  mkdirSync(home, { recursive: true, mode: 0o700 })
  chmodSync(home, 0o700)
  writeFileSync(file, `${JSON.stringify({ model, thinking }, null, 2)}\n`, { mode: 0o600 })
  chmodSync(file, 0o600)
}
