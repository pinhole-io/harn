export type ModelItem = {
  id: string
  category: string
  label: string
  description?: string
  shortcut?: string
}

export type PaletteRow =
  | { kind: 'header'; category: string }
  | { kind: 'gap' }
  | { kind: 'item'; item: ModelItem; index: number }

const MAX_MODEL_BYTES = 256

/** A model id the server will accept. */
export function validModelName(value: string): boolean {
  if (new TextEncoder().encode(value).byteLength > MAX_MODEL_BYTES || value.length === 0) {
    return false
  }
  for (const ch of value) {
    const code = ch.codePointAt(0) ?? 0
    if (code <= 31 || code === 127 || ch.trim() === '') return false
  }
  return true
}

export function enabledLabel(enabled: readonly string[] | null): string {
  return enabled === null ? 'all' : String(enabled.length)
}

export function commandItems(
  current: string,
  enabled: readonly string[] | null,
  thinking: string,
): ModelItem[] {
  const model = current.trim()
  const level = thinking.trim() || 'none'
  return [
    {
      id: 'switch-model',
      category: 'Model',
      label: 'Switch model',
      description: model || undefined,
      shortcut: 'tab',
    },
    {
      id: 'switch-reasoning',
      category: 'Model',
      label: 'Switch reasoning',
      description: level,
    },
    {
      id: 'enabled-models',
      category: 'Model',
      label: 'Enabled models',
      description: enabledLabel(enabled),
    },
    {
      id: 'switch-conversation',
      category: 'Session',
      label: 'Switch conversation',
      description: 'choose a conversation',
    },
    {
      id: 'tool-approvals',
      category: 'Permissions',
      label: 'Tool approvals',
      description: 'skip or require prompts',
    },
    {
      id: 'plugin-settings',
      category: 'Plugins',
      label: 'Plugin settings',
      description: 'configure registered plugins',
    },
  ]
}

/** Filter items. On the commands page, matches collapse into Suggested. */
export function filterPalette(
  items: readonly ModelItem[],
  query: string,
  collapseSuggested: boolean,
): ModelItem[] {
  const filtered = filterModels(items, query)
  if (!collapseSuggested || !query.trim()) return filtered
  return filtered.map((item) => ({ ...item, category: 'Suggested' }))
}

export function reasoningItems(levels: readonly string[], current: string): ModelItem[] {
  return levels.map((level) => ({
    id: level,
    category: 'Reasoning',
    label: level,
    description: level === current ? 'current' : undefined,
  }))
}

function catalogItems(
  ids: readonly string[],
  mark: (id: string) => string | undefined,
): ModelItem[] {
  const items: ModelItem[] = []
  for (const id of ids) {
    const trimmed = id.trim()
    if (!trimmed) continue
    const split = trimmed.indexOf(':')
    const provider = split > 0 ? trimmed.slice(0, split) : ''
    const label = split > 0 ? trimmed.slice(split + 1) : trimmed
    items.push({
      id: trimmed,
      category: provider ? provider.charAt(0).toUpperCase() + provider.slice(1) : 'Other',
      label: label || trimmed,
      description: mark(trimmed),
    })
  }
  return items
}

export function modelItems(ids: readonly string[], current: string): ModelItem[] {
  return catalogItems(ids, (id) => (id === current ? 'current' : undefined))
}

export function enabledItems(
  ids: readonly string[],
  enabled: readonly string[] | null,
): ModelItem[] {
  const allow = enabled === null ? null : new Set(enabled)
  return catalogItems(ids, (id) => (allow === null || allow.has(id) ? 'enabled' : undefined))
}

/** `null` means every catalog model is available. */
export function availableModels(
  catalog: readonly string[],
  enabled: readonly string[] | null,
): string[] {
  if (enabled === null) return [...catalog]
  const allow = new Set(enabled)
  return catalog.filter((id) => allow.has(id))
}

/** Turn one model on or off. A full set returns `null`. */
export function toggleEnabled(
  catalog: readonly string[],
  enabled: readonly string[] | null,
  id: string,
): string[] | null {
  const base = enabled === null ? [...catalog] : [...enabled]
  const next = base.includes(id) ? base.filter((item) => item !== id) : [...base, id]
  if (catalog.length > 0 && catalog.every((model) => next.includes(model))) return null
  return next
}

export function filterModels(items: readonly ModelItem[], query: string): ModelItem[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return [...items]
  return items.filter((item) =>
    [item.label, item.description ?? '', item.category, item.id, item.shortcut ?? '']
      .join(' ')
      .toLowerCase()
      .includes(needle),
  )
}

export function paletteRows(items: readonly ModelItem[]): PaletteRow[] {
  const rows: PaletteRow[] = []
  let index = 0
  let last = ''
  for (const item of items) {
    if (item.category !== last) {
      if (last) rows.push({ kind: 'gap' })
      rows.push({ kind: 'header', category: item.category })
      last = item.category
    }
    rows.push({ kind: 'item', item, index })
    index += 1
  }
  return rows
}

export function clampIndex(index: number, length: number): number {
  if (length <= 0) return 0
  return ((index % length) + length) % length
}

export function windowRows(
  rows: readonly PaletteRow[],
  itemIndex: number,
  height: number,
): PaletteRow[] {
  if (rows.length === 0 || height <= 0) return []
  const selected = rows.findIndex((row) => row.kind === 'item' && row.index === itemIndex)
  const anchor = selected >= 0 ? selected : 0
  const size = Math.min(height, rows.length)
  let start = Math.max(0, anchor - Math.floor(size / 2))
  if (start + size > rows.length) start = rows.length - size
  return rows.slice(start, start + size)
}
