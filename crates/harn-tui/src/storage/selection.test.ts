import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import { choiceToSend, keptModel, readSelection, selectionPath, writeSelection } from './selection'

function home(): { HARN_HOME: string } {
  return { HARN_HOME: mkdtempSync(path.join(tmpdir(), 'harn-selection-')) }
}

test('a missing file keeps the server choice', () => {
  const env = home()
  expect(readSelection(env)).toBeNull()
  expect(selectionPath(env)).toBe(path.join(env.HARN_HOME, 'model.json'))
})

test('the model and thinking level round-trip', () => {
  const env = home()
  writeSelection({ model: 'openai:gpt-6-luna', thinking: 'HIGH' }, env)
  expect(readSelection(env)).toEqual({ model: 'openai:gpt-6-luna', thinking: 'high' })
  expect(statSync(env.HARN_HOME).mode & 0o777).toBe(0o700)
  expect(statSync(selectionPath(env)).mode & 0o777).toBe(0o600)
})

test('a saved model stays when the server is still the default', () => {
  expect(keptModel('', 'openrouter:deepseek/deepseek-v4.1-flash', 'openai:gpt-6-luna')).toBe(
    'openrouter:deepseek/deepseek-v4.1-flash',
  )
  expect(keptModel('openrouter:deepseek/deepseek-v4.1-flash', undefined, 'openai:gpt-6-luna')).toBe(
    'openrouter:deepseek/deepseek-v4.1-flash',
  )
  expect(
    choiceToSend(
      { model: 'openrouter:deepseek/deepseek-v4.1-flash', thinking: 'high' },
      { model: 'openai:gpt-6-luna', thinking: 'none' },
    ),
  ).toEqual({ model: 'openrouter:deepseek/deepseek-v4.1-flash', thinking: 'high' })
  expect(
    choiceToSend(
      { model: 'openrouter:deepseek/deepseek-v4.1-flash', thinking: 'high' },
      { model: 'openrouter:deepseek/deepseek-v4.1-flash', thinking: 'high' },
    ),
  ).toEqual({ model: '', thinking: '' })
})

test('a bad field is dropped and a bad file is ignored', () => {
  const env = home()
  mkdirSync(env.HARN_HOME, { recursive: true })
  const file = selectionPath(env)
  writeFileSync(file, JSON.stringify({ model: 'bad name', thinking: 'low' }))
  expect(readSelection(env)).toEqual({ thinking: 'low' })
  writeFileSync(file, JSON.stringify({ model: 'openai:luna', thinking: 'maxed' }))
  expect(readSelection(env)).toEqual({ model: 'openai:luna' })
  writeFileSync(file, '{')
  expect(readSelection(env)).toBeNull()
  writeFileSync(file, 'x'.repeat(64 * 1024 + 1))
  expect(readSelection(env)).toBeNull()
})
