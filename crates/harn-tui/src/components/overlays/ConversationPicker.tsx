import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useMemo, useState } from 'react'
import { clampIndex } from '../../features/models/models'
import type { ConversationSummary } from '../../gen/harn_pb'
import { theme } from '../../rendering/theme'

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
  const active = clampIndex(selected, visible.length)
  const width = Math.max(42, Math.min(96, dimensions.width - 2))
  const height = Math.max(10, Math.min(24, dimensions.height - 2))
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))
  const listHeight = Math.max(3, height - 5)
  const start = Math.max(
    0,
    Math.min(active - Math.floor(listHeight / 2), visible.length - listHeight),
  )

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      onClose()
      return
    }
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      setSelected((index) => clampIndex(index + (key.name === 'up' ? -1 : 1), visible.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      const summary = visible[active]
      if (summary) onSelect(summary.id)
    }
  })

  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
        zIndex: 11,
      }}
    >
      <box
        style={{
          backgroundColor: theme.surface,
          border: true,
          borderColor: theme.border,
          flexDirection: 'column',
          height,
          left,
          padding: 1,
          position: 'absolute',
          top,
          width,
        }}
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
              key.name === 'escape' ||
              key.name === 'esc' ||
              key.name === 'up' ||
              key.name === 'down' ||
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
            visible.slice(start, start + listHeight).map((summary, index) => {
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
      </box>
    </box>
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
