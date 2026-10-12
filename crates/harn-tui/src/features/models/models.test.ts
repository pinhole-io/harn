import { expect, test } from 'bun:test'

import { centeredListWindow } from '../../components/overlays/pickerNavigation'
import {
  availableModels,
  commandItems,
  enabledItems,
  filterModels,
  modelItems,
  paletteRows,
  toggleEnabled,
} from './models'

test('the command page offers switch model', () => {
  const items = commandItems('openai:luna', null, 'high')
  expect(items[0]).toEqual({
    id: 'switch-model',
    category: 'Suggested',
    label: 'Switch model',
    description: 'openai:luna',
    shortcut: 'tab',
  })
  expect(items[1]).toMatchObject({
    id: 'switch-reasoning',
    label: 'Switch reasoning',
    description: 'high',
  })
  expect(items[3]).toMatchObject({
    id: 'enabled-models',
    label: 'Enabled models',
    description: 'all',
  })
  expect(commandItems('', ['openai:luna'], 'none')[3]?.description).toBe('1')
  expect(filterModels(items, 'switch model')).toHaveLength(1)
  expect(filterModels(items, 'missing')).toHaveLength(0)
})

test('enabled models limit the switch list', () => {
  const catalog = ['openai:luna', 'anthropic:claude']
  expect(availableModels(catalog, null)).toEqual(catalog)
  expect(enabledItems(catalog, null).every((item) => item.description === 'enabled')).toBe(true)
  const one = toggleEnabled(catalog, null, 'anthropic:claude')
  expect(one).toEqual(['openai:luna'])
  expect(availableModels(catalog, one)).toEqual(['openai:luna'])
  expect(toggleEnabled(catalog, one, 'anthropic:claude')).toBeNull()
})

test('models group by provider and mark the current row', () => {
  const items = modelItems(['openai:luna', 'anthropic:claude', 'bare'], 'anthropic:claude')
  expect(items.map((item) => item.category)).toEqual(['Openai', 'Anthropic', 'Other'])
  expect(items[1]?.description).toBe('current')
  expect(items[0]?.label).toBe('luna')
  const rows = paletteRows(items)
  expect(rows[0]).toEqual({ kind: 'header', category: 'Openai' })
  expect(rows.some((row) => row.kind === 'gap')).toBe(true)
})

test('search matches the label, the provider, and the id', () => {
  const items = modelItems(['openai:luna', 'anthropic:claude'], '')
  expect(filterModels(items, 'cla').map((item) => item.id)).toEqual(['anthropic:claude'])
  expect(filterModels(items, 'openai').map((item) => item.id)).toEqual(['openai:luna'])
  expect(filterModels(items, '  ')).toHaveLength(2)
})

test('the window keeps the selected row on screen', () => {
  const items = modelItems(
    Array.from({ length: 20 }, (_, n) => `openai:m${n}`),
    '',
  )
  const rows = paletteRows(items)
  const selected = rows.findIndex((row) => row.kind === 'item' && row.index === 15)
  const { start, end } = centeredListWindow(selected, rows.length, 5)
  const window = rows.slice(start, end)
  expect(window).toHaveLength(5)
  expect(window.some((row) => row.kind === 'item' && row.index === 15)).toBe(true)
})
