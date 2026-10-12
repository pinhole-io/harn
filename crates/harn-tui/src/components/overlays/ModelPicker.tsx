import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useEffect, useMemo, useRef, useState } from 'react'

import {
  commandItems,
  enabledItems,
  filterModels,
  modelItems,
  paletteRows,
  reasoningItems,
} from '../../features/models/models'
import { reasoningChoices } from '../../features/models/reasoning'
import { theme } from '../../rendering/theme'
import { ModalFrame } from './ModalFrame'
import {
  centeredListWindow,
  isEnterKey,
  isEscapeKey,
  isKeyboardRelease,
  movePickerIndex,
  pickerMovement,
  wrapPickerIndex,
} from './pickerNavigation'

export function ModelPicker({
  current,
  enabled,
  thinking,
  models,
  page,
  canBack,
  onBack,
  onClose,
  onOpenEnabled,
  onOpenModels,
  onOpenReasoning,
  onOpenConversations,
  onSelect,
  onSelectReasoning,
  onToggleEnabled,
}: {
  current: string
  enabled: readonly string[] | null
  thinking: string
  models: readonly string[]
  page: 'commands' | 'models' | 'enabled' | 'reasoning'
  canBack: boolean
  onBack: () => void
  onClose: () => void
  onOpenEnabled: () => void
  onOpenModels: () => void
  onOpenReasoning: () => void
  onOpenConversations: () => void
  onSelect: (id: string) => void
  onSelectReasoning: (level: string) => void
  onToggleEnabled: (id: string) => void
}) {
  const dimensions = useTerminalDimensions()
  const canBackRef = useRef(canBack)
  canBackRef.current = canBack
  const pageRef = useRef(page)
  pageRef.current = page
  const [query, setQuery] = useState('')
  const [selected, setSelected] = useState(0)
  const items = useMemo(() => {
    if (page === 'commands') return commandItems(current, enabled, thinking)
    if (page === 'enabled') return enabledItems(models, enabled)
    if (page === 'reasoning') return reasoningItems(reasoningChoices(current), thinking)
    return modelItems(models, current)
  }, [current, enabled, models, page, thinking])
  const visible = useMemo(() => filterModels(items, query), [items, query])
  const rows = useMemo(() => paletteRows(visible), [visible])
  const active = wrapPickerIndex(selected, visible.length)
  const modalWidth = Math.max(24, Math.min(64, dimensions.width - 2))
  const modalHeight = Math.max(14, Math.min(24, dimensions.height - 2))
  const listHeight = Math.max(3, modalHeight - 7)
  const activeRow = rows.findIndex((row) => row.kind === 'item' && row.index === active)
  const rowWindow = centeredListWindow(activeRow >= 0 ? activeRow : 0, rows.length, listHeight)
  const shown = rows.slice(rowWindow.start, rowWindow.end)

  useEffect(() => {
    setQuery('')
    setSelected(0)
  }, [page])

  useEffect(() => {
    setSelected(0)
  }, [query])

  function choose(index = active): void {
    const item = visible[index]
    if (!item) return
    if (pageRef.current === 'commands') {
      if (item.id === 'enabled-models') onOpenEnabled()
      else if (item.id === 'switch-reasoning') onOpenReasoning()
      else if (item.id === 'switch-conversation') onOpenConversations()
      else onOpenModels()
      return
    }
    if (pageRef.current === 'enabled') onToggleEnabled(item.id)
    else if (pageRef.current === 'reasoning') onSelectReasoning(item.id)
    else onSelect(item.id)
  }

  useKeyboard((key) => {
    if (isKeyboardRelease(key.eventType)) return
    if (key.name === 'tab') {
      key.preventDefault()
      return
    }
    if (isEscapeKey(key.name)) {
      key.preventDefault()
      if (
        pageRef.current === 'enabled' ||
        pageRef.current === 'reasoning' ||
        (pageRef.current === 'models' && canBackRef.current)
      ) {
        onBack()
      } else onClose()
      return
    }
    const movement = pickerMovement(key.name)
    if (movement !== null) {
      key.preventDefault()
      if (visible.length === 0) return
      setSelected((index) => movePickerIndex(index, visible.length, movement))
      return
    }
    if (isEnterKey(key.name)) {
      key.preventDefault()
      choose()
    }
  })

  return (
    <ModalFrame
      dimensions={dimensions}
      width={modalWidth}
      height={modalHeight}
      zIndex={10}
      panelStyle={{ padding: 1 }}
    >
      <box
        style={{
          flexDirection: 'row',
          flexShrink: 0,
          height: 1,
          justifyContent: 'space-between',
          marginBottom: 1,
          width: '100%',
        }}
      >
        <text fg={theme.text}>
          {page === 'commands'
            ? 'Commands'
            : page === 'enabled'
              ? 'Enabled models'
              : page === 'reasoning'
                ? 'Select reasoning'
                : 'Select model'}
        </text>
        <text fg={theme.textFaint}>esc</text>
      </box>
      <box
        style={{
          backgroundColor: theme.surfaceRaised,
          flexShrink: 0,
          height: 1,
          marginBottom: 1,
          paddingLeft: 1,
          paddingRight: 1,
          width: '100%',
        }}
      >
        <input
          focused
          value={query}
          placeholder="Search"
          placeholderColor={theme.textMuted}
          textColor={theme.text}
          focusedTextColor={theme.text}
          cursorColor={theme.paletteSelection}
          backgroundColor={theme.surfaceRaised}
          focusedBackgroundColor={theme.surfaceRaised}
          onInput={setQuery}
          onSubmit={() => choose()}
          onKeyDown={(key) => {
            if (
              isEscapeKey(key.name) ||
              pickerMovement(key.name) !== null ||
              key.name === 'tab' ||
              key.name === 'return' ||
              key.name === 'enter'
            ) {
              key.preventDefault()
            }
          }}
        />
      </box>
      <box style={{ flexDirection: 'column', flexGrow: 1, height: listHeight, width: '100%' }}>
        {shown.length === 0 ? (
          <text fg={theme.textFaint}>No matches</text>
        ) : (
          shown.map((row, rowIndex) => {
            if (row.kind === 'header') {
              return (
                <text key={`h-${row.category}`} fg={theme.paletteCategory}>
                  {row.category}
                </text>
              )
            }
            if (row.kind === 'gap') {
              return <box key={`gap-${rowIndex}`} style={{ height: 1, width: '100%' }} />
            }
            const marked = row.index === active
            return (
              <box
                key={row.item.id}
                style={{
                  backgroundColor: marked ? theme.paletteSelection : theme.surface,
                  flexDirection: 'row',
                  height: 1,
                  justifyContent: 'space-between',
                  paddingLeft: 1,
                  paddingRight: 1,
                  width: '100%',
                }}
              >
                <text fg={marked ? theme.paletteSelectionText : theme.text}>
                  {row.item.label}
                  {row.item.description ? `  ${row.item.description}` : ''}
                </text>
                {row.item.shortcut ? (
                  <text fg={marked ? theme.paletteSelectionText : theme.textFaint}>
                    {row.item.shortcut}
                  </text>
                ) : null}
              </box>
            )
          })
        )}
      </box>
    </ModalFrame>
  )
}
