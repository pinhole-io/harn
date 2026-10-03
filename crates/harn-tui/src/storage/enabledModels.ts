import { chmodSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { validModelName } from '../features/models/models'
import { harnHome } from '../platform/home'

const FILE_NAME = 'enabled-models.json'
const MAX_FILE_BYTES = 64 * 1024
const MAX_MODELS = 512

export function enabledModelsPath(env: NodeJS.ProcessEnv = process.env): string {
  return path.join(harnHome(env), FILE_NAME)
}

/** Stored names. `null` means the file is absent or unusable, so every model stays available. */
export function readEnabledModels(env: NodeJS.ProcessEnv = process.env): string[] | null {
  const file = enabledModelsPath(env)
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
  const models = (body as { models?: unknown }).models
  if (!Array.isArray(models)) return null
  const out: string[] = []
  for (const item of models) {
    if (out.length === MAX_MODELS) break
    if (typeof item !== 'string' || !validModelName(item) || out.includes(item)) continue
    out.push(item)
  }
  return out
}

/** Save the set. `null` deletes the file so a later catalog model stays available. */
export function writeEnabledModels(
  models: readonly string[] | null,
  env: NodeJS.ProcessEnv = process.env,
): void {
  const file = enabledModelsPath(env)
  if (models === null) {
    rmSync(file, { force: true })
    return
  }
  const kept: string[] = []
  for (const model of models) {
    if (kept.length === MAX_MODELS) break
    if (!validModelName(model) || kept.includes(model)) continue
    kept.push(model)
  }
  const home = harnHome(env)
  mkdirSync(home, { recursive: true, mode: 0o700 })
  chmodSync(home, 0o700)
  writeFileSync(file, `${JSON.stringify({ models: kept }, null, 2)}\n`, { mode: 0o600 })
  chmodSync(file, 0o600)
}
