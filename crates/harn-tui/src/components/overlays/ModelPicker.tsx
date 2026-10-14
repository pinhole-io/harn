import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useEffect, useMemo, useRef, useState } from 'react'

import {
  clampIndex,
  commandItems,
  enabledItems,
  filterPalette,
  modelItems,
  paletteRows,
  reasoningItems,
  windowRows,
} from '../../features/models/models'
import { reasoningChoices } from '../../features/models/reasoning'
import { theme } from '../../rendering/theme'
import {
  calculateModalLayout,
  ModalBody,
  ModalHeader,
  ModalShell,
  modalBodyRows,
} from './ModalShell'

export function ModelPicker({
  current,
  enabled,
  thinking,
  reasoningLevels,
  models,
  page,
  canBack,
  onBack,
  onClose,
  onOpenEnabled,
  onOpenModels,
  onOpenPluginSettings,
  onOpenToolApprovals,
  onOpenReasoning,
  onOpenConversations,
  onSelect,
  onSelectReasoning,
  onToggleEnabled,
}: {
  current: string
  enabled: readonly string[] | null
  thinking: string
  reasoningLevels: readonly string[]
  models: readonly string[]
  page: 'commands' | 'models' | 'enabled' | 'reasoning'
  canBack: boolean
  onBack: () => void
  onClose: () => void
  onOpenEnabled: () => void
  onOpenModels: () => void
  onOpenPluginSettings: () => void
  onOpenToolApprovals: () => void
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
    if (page === 'reasoning') return reasoningItems(reasoningChoices(reasoningLevels), thinking)
    return modelItems(models, current)
  }, [current, enabled, models, page, reasoningLevels, thinking])
  const visible = useMemo(
    () => filterPalette(items, query, page === 'commands'),
    [items, page, query],
  )
  const rows = useMemo(() => paletteRows(visible), [visible])
  const active = clampIndex(selected, visible.length)
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 64,
    preferredHeight: 24,
    minimumWidth: 24,
    minimumHeight: 14,
  })
  const listHeight = modalBodyRows(layout, 4)
  const shown = windowRows(rows, active, listHeight)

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
      else if (item.id === 'plugin-settings') onOpenPluginSettings()
      else if (item.id === 'tool-approvals') onOpenToolApprovals()
      else onOpenModels()
      return
    }
    if (pageRef.current === 'enabled') onToggleEnabled(item.id)
    else if (pageRef.current === 'reasoning') onSelectReasoning(item.id)
    else onSelect(item.id)
  }

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'tab') {
      key.preventDefault()
      return
    }
    if (key.name === 'escape' || key.name === 'esc') {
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
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      if (visible.length === 0) return
      const delta = key.name === 'up' ? -1 : 1
      setSelected((index) => clampIndex(index + delta, visible.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      choose()
    }
  })

  const title =
    page === 'commands'
      ? 'Commands'
      : page === 'enabled'
        ? 'Enabled models'
        : page === 'reasoning'
          ? 'Select reasoning'
          : 'Select model'

  return (
    <ModalShell layout={layout}>
      <ModalHeader title={title} />
      <box
        style={{
          backgroundColor: theme.surface,
          flexShrink: 0,
          height: 1,
          width: '100%',
        }}
      />
      <box
        style={{
          backgroundColor: theme.surfaceRaised,
          flexShrink: 0,
          height: 1,
          overflow: 'hidden',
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
              key.name === 'escape' ||
              key.name === 'esc' ||
              key.name === 'up' ||
              key.name === 'down' ||
              key.name === 'tab' ||
              key.name === 'return' ||
              key.name === 'enter'
            ) {
              key.preventDefault()
            }
          }}
        />
      </box>
      <box
        style={{
          backgroundColor: theme.surface,
          flexShrink: 0,
          height: 1,
          width: '100%',
        }}
      />
      <ModalBody>
        <box style={{ flexDirection: 'column', height: listHeight, width: '100%' }}>
          {shown.length === 0 ? (
            <text bg={theme.surface} fg={theme.textFaint} wrapMode="none" truncate>
              No matches
            </text>
          ) : (
            shown.map((row, rowIndex) => {
              if (row.kind === 'header') {
                return (
                  <text
                    key={`h-${row.category}`}
                    bg={theme.surface}
                    fg={theme.paletteCategory}
                    wrapMode="none"
                    truncate
                  >
                    {row.category}
                  </text>
                )
              }
              if (row.kind === 'gap') {
                return <box key={`gap-${rowIndex}`} style={{ height: 1, width: '100%' }} />
              }
              const marked = row.index === active
              const background = marked ? theme.paletteSelection : theme.surface
              const foreground = marked ? theme.paletteSelectionText : theme.text
              const label = `${row.item.label}${
                row.item.description ? `  ${row.item.description}` : ''
              }`
              return (
                <box
                  key={row.item.id}
                  style={{
                    backgroundColor: background,
                    flexDirection: 'row',
                    flexShrink: 0,
                    height: 1,
                    justifyContent: 'space-between',
                    overflow: 'hidden',
                    paddingLeft: 1,
                    paddingRight: 1,
                    width: '100%',
                  }}
                >
                  <text
                    bg={background}
                    fg={foreground}
                    wrapMode="none"
                    truncate
                    style={{ flexGrow: 1, minWidth: 0 }}
                  >
                    {label}
                  </text>
                  {row.item.shortcut ? (
                    <text
                      bg={background}
                      fg={marked ? theme.paletteSelectionText : theme.textFaint}
                      wrapMode="none"
                    >
                      {row.item.shortcut}
                    </text>
                  ) : null}
                </box>
              )
            })
          )}
        </box>
      </ModalBody>
    </ModalShell>
  )
}
