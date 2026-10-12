import { expect, test } from 'bun:test'

import { centeredListWindow } from '../../components/overlays/pickerNavigation'
import {
  availableModels,
  commandItems,
  enabledItems,
  filterModels,
  filterPalette,
  modelItems,
  paletteRows,
  toggleEnabled,
} from './models'

test('the command page offers switch model', () => {
  const items = commandItems('openai:luna', null, 'high')
  expect(items[0]).toEqual({
    id: 'switch-model',
    category: 'Model',
    label: 'Switch model',
    description: 'openai:luna',
    shortcut: 'tab',
  })
  expect(items[1]).toMatchObject({
    id: 'switch-reasoning',
    category: 'Model',
    label: 'Switch reasoning',
    description: 'high',
  })
  expect(items[2]).toMatchObject({
    id: 'enabled-models',
    category: 'Model',
    label: 'Enabled models',
    description: 'all',
  })
  expect(items.map((item) => item.category)).toEqual([
    'Model',
    'Model',
    'Model',
    'Session',
    'Permissions',
    'Plugins',
  ])
  expect(items.find((item) => item.id === 'tool-approvals')).toMatchObject({
    category: 'Permissions',
    label: 'Tool approvals',
  })
  expect(commandItems('', ['openai:luna'], 'none')[2]?.description).toBe('1')
  expect(filterModels(items, 'switch model')).toHaveLength(1)
  expect(filterModels(items, 'missing')).toHaveLength(0)
})

test('commands keep sections until search starts', () => {
  const items = commandItems('openai:luna', null, 'high')
  const empty = filterPalette(items, '', true)
  expect(
    paletteRows(empty)
      .filter((row) => row.kind === 'header')
      .map((row) => row.category),
  ).toEqual(['Model', 'Session', 'Permissions', 'Plugins'])
  const searched = filterPalette(items, 'switch', true)
  expect(searched.every((item) => item.category === 'Suggested')).toBe(true)
  expect(paletteRows(searched)).toEqual([
    { kind: 'header', category: 'Suggested' },
    {
      kind: 'item',
      index: 0,
      item: expect.objectContaining({ id: 'switch-model', category: 'Suggested' }),
    },
    {
      kind: 'item',
      index: 1,
      item: expect.objectContaining({ id: 'switch-reasoning', category: 'Suggested' }),
    },
    {
      kind: 'item',
      index: 2,
      item: expect.objectContaining({ id: 'switch-conversation', category: 'Suggested' }),
    },
  ])
  expect(filterPalette(items, 'switch', false)[0]?.category).toBe('Model')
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
