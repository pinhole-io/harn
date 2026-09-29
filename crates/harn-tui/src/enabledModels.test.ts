import { expect, test } from 'bun:test'
import { chmodSync, mkdirSync, mkdtempSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import { enabledModelsPath, readEnabledModels, writeEnabledModels } from './enabledModels'

function home(): { HARN_HOME: string } {
  return { HARN_HOME: mkdtempSync(path.join(tmpdir(), 'harn-enabled-')) }
}

test('a missing file means every model', () => {
  const env = home()
  expect(readEnabledModels(env)).toBeNull()
  expect(enabledModelsPath(env)).toBe(path.join(env.HARN_HOME, 'enabled-models.json'))
})

test('the file round-trips and uses private modes', () => {
  const env = home()
  writeEnabledModels(['openai:luna', 'bad name', 'openai:luna'], env)
  expect(readEnabledModels(env)).toEqual(['openai:luna'])
  expect(statSync(env.HARN_HOME).mode & 0o777).toBe(0o700)
  expect(statSync(enabledModelsPath(env)).mode & 0o777).toBe(0o600)
  writeEnabledModels(null, env)
  expect(readEnabledModels(env)).toBeNull()
  writeEnabledModels([], env)
  expect(readEnabledModels(env)).toEqual([])
})

test('the store keeps at most 512 names', () => {
  const env = home()
  const names = Array.from({ length: 513 }, (_, n) => `openai:m${n}`)
  writeEnabledModels(names, env)
  expect(readEnabledModels(env)).toHaveLength(512)
})

test('a bad or huge file means every model', () => {
  const env = home()
  mkdirSync(env.HARN_HOME, { recursive: true })
  const file = enabledModelsPath(env)
  writeFileSync(file, '{')
  expect(readEnabledModels(env)).toBeNull()
  writeFileSync(file, `${'x'.repeat(64 * 1024 + 1)}`)
  chmodSync(file, 0o600)
  expect(readEnabledModels(env)).toBeNull()
})
