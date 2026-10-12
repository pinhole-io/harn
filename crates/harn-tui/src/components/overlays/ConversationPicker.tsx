import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useMemo, useState } from 'react'
import type { ConversationSummary } from '../../gen/harn_pb'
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

export function filterConversations(
  summaries: readonly ConversationSummary[],
  query: string,
): ConversationSummary[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return [...summaries]
  return summaries.filter((summary) =>
    [summary.preview, summary.id, summary.updatedAt, String(summary.entryCount)]
      .join(' ')
      .toLowerCase()
      .includes(needle),
  )
}

export function ConversationPicker({
  summaries,
  currentId,
  runningIds,
  onClose,
  onSelect,
}: {
  summaries: readonly ConversationSummary[]
  currentId: string
  runningIds: ReadonlySet<string>
  onClose: () => void
  onSelect: (id: string) => void
}) {
  const dimensions = useTerminalDimensions()
  const [query, setQuery] = useState('')
  const [selected, setSelected] = useState(0)
  const visible = useMemo(() => filterConversations(summaries, query), [summaries, query])
  const active = wrapPickerIndex(selected, visible.length)
  const width = Math.max(42, Math.min(96, dimensions.width - 2))
  const height = Math.max(10, Math.min(24, dimensions.height - 2))
  const listHeight = Math.max(3, height - 5)
  const { start, end } = centeredListWindow(active, visible.length, listHeight)

  useKeyboard((key) => {
    if (isKeyboardRelease(key.eventType)) return
    if (isEscapeKey(key.name)) {
      key.preventDefault()
      onClose()
      return
    }
    const movement = pickerMovement(key.name)
    if (movement !== null) {
      key.preventDefault()
      setSelected((index) => movePickerIndex(index, visible.length, movement))
      return
    }
    if (isEnterKey(key.name)) {
      key.preventDefault()
      const summary = visible[active]
      if (summary) onSelect(summary.id)
    }
  })

  return (
    <ModalFrame
      dimensions={dimensions}
      width={width}
      height={height}
      zIndex={11}
      panelStyle={{ border: true, borderColor: theme.border, padding: 1 }}
    >
      <text fg={theme.text}>Conversations</text>
      <input
        focused
        value={query}
        placeholder="Search conversations"
        placeholderColor={theme.textMuted}
        textColor={theme.text}
        focusedTextColor={theme.text}
        cursorColor={theme.paletteSelection}
        backgroundColor={theme.surfaceRaised}
        focusedBackgroundColor={theme.surfaceRaised}
        onInput={(value) => {
          setQuery(value)
          setSelected(0)
        }}
        onKeyDown={(key) => {
          if (
            isEscapeKey(key.name) ||
            pickerMovement(key.name) !== null ||
            key.name === 'return' ||
            key.name === 'enter'
          ) {
            key.preventDefault()
          }
        }}
      />
      <box style={{ flexDirection: 'column', flexGrow: 1, height: listHeight, width: '100%' }}>
        {visible.length === 0 ? (
          <text fg={theme.textFaint}>No conversations</text>
        ) : (
          visible.slice(start, end).map((summary, index) => {
            const row = start + index
            const marked = row === active
            const current = summary.id === currentId
            const running = runningIds.has(summary.id)
            return (
              <box
                key={summary.id}
                style={{
                  backgroundColor: marked ? theme.paletteSelection : theme.surface,
                  flexDirection: 'column',
                  height: 2,
                  paddingLeft: 1,
                  width: '100%',
                }}
              >
                <text fg={marked ? theme.paletteSelectionText : theme.text}>
                  {marked ? '> ' : '  '}
                  {current ? '● ' : '  '}
                  {running ? '▶ ' : '  '}
                  {summary.preview || 'New conversation'}
                </text>
                <text fg={marked ? theme.paletteSelectionText : theme.textFaint}>
                  {'   '}
                  {formatActivity(summary.updatedAt)} · {summary.entryCount} entries · #
                  {summary.id.slice(-8)}
                </text>
              </box>
            )
          })
        )}
      </box>
    </ModalFrame>
  )
}

function formatActivity(value: string): string {
  const time = Date.parse(value)
  if (!Number.isFinite(time)) return value || 'unknown time'
  const elapsed = Math.max(0, Date.now() - time)
  if (elapsed < 60_000) return 'now'
  if (elapsed < 3_600_000) return `${Math.floor(elapsed / 60_000)}m ago`
  if (elapsed < 86_400_000) return `${Math.floor(elapsed / 3_600_000)}h ago`
  return new Date(time).toISOString().slice(0, 10)
}
