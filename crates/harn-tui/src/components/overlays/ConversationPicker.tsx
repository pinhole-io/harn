import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useMemo, useState } from 'react'
import { clampIndex } from '../../features/models/models'
import { ConversationOrigin, type ConversationSummary } from '../../gen/harn_pb'
import { sanitizeTerminalText } from '../../rendering/terminalText'
import { theme } from '../../rendering/theme'
import {
  calculateModalLayout,
  ModalBody,
  ModalHeader,
  ModalShell,
  modalBodyRows,
  visibleItems,
} from './ModalShell'

export type ConversationFilter = 'user' | 'background'

export function conversationFilterLabel(filter: ConversationFilter): string {
  return filter === 'user'
    ? 'Filter: [User created]  Background  (Tab)'
    : 'Filter: User created  [Background]  (Tab)'
}

export function filterConversations(
  summaries: readonly ConversationSummary[],
  query: string,
  filter: ConversationFilter = 'user',
): ConversationSummary[] {
  const byOrigin = summaries.filter((summary) =>
    filter === 'background'
      ? summary.origin === ConversationOrigin.DISPATCHER
      : summary.origin !== ConversationOrigin.DISPATCHER,
  )
  const needle = query.trim().toLowerCase()
  if (!needle) return byOrigin
  return byOrigin.filter((summary) =>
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
  const [filter, setFilter] = useState<ConversationFilter>('user')
  const [selected, setSelected] = useState(0)
  const filterLabel = conversationFilterLabel(filter)
  const visible = useMemo(
    () => filterConversations(summaries, query, filter),
    [summaries, query, filter],
  )
  const active = clampIndex(selected, visible.length)
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 96,
    preferredHeight: 24,
    minimumWidth: 42,
    minimumHeight: 10,
  })
  const listRows = modalBodyRows(layout, 3)
  const visibleCount = visibleItems(listRows, 2)
  const start = Math.max(
    0,
    Math.min(active - Math.floor(visibleCount / 2), visible.length - visibleCount),
  )

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      onClose()
      return
    }
    if (key.name === 'tab') {
      key.preventDefault()
      setFilter((current) => (current === 'user' ? 'background' : 'user'))
      setSelected(0)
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
    <ModalShell layout={layout}>
      <ModalHeader title="Conversations" />
      <text
        bg={theme.surface}
        fg={theme.textMuted}
        wrapMode="none"
        truncate
        style={{ flexShrink: 0, height: 1, width: '100%' }}
      >
        {filterLabel}
      </text>
      <box
        style={{
          backgroundColor: theme.surfaceRaised,
          flexShrink: 0,
          height: 1,
          overflow: 'hidden',
          width: '100%',
        }}
      >
        <input
          focused
          value={query}
          placeholder="Search conversations"
          placeholderColor={theme.textMuted}
          textColor={theme.text}
          focusedTextColor={theme.text}
          cursorColor={theme.textMuted}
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
              key.name === 'enter' ||
              key.name === 'tab'
            ) {
              key.preventDefault()
            }
          }}
        />
      </box>
      <ModalBody>
        <box style={{ flexDirection: 'column', height: listRows, width: '100%' }}>
          {visible.length === 0 ? (
            <text bg={theme.surface} fg={theme.textFaint} wrapMode="none" truncate>
              No conversations
            </text>
          ) : (
            visible.slice(start, start + visibleCount).map((summary, index) => {
              const row = start + index
              const marked = row === active
              const current = summary.id === currentId
              const running = runningIds.has(summary.id)
              const background = marked ? theme.paletteSelection : theme.surface
              const foreground = marked ? theme.paletteSelectionText : theme.text
              const marker = `${marked ? '> ' : '  '}${current ? '● ' : '  '}${
                running ? '▶ ' : '  '
              }`
              const preview = sanitizeTerminalText(
                `${marker}${summary.preview || 'New conversation'}`,
              )
              const activity = sanitizeTerminalText(
                `   ${formatActivity(summary.updatedAt)} · ${summary.entryCount} entries · #${summary.id.slice(-8)}`,
              )
              return (
                <box
                  key={summary.id}
                  style={{
                    backgroundColor: background,
                    flexDirection: 'column',
                    flexShrink: 0,
                    height: 2,
                    paddingLeft: 1,
                    width: '100%',
                  }}
                >
                  <text bg={background} fg={foreground} wrapMode="none" truncate>
                    {preview}
                  </text>
                  <text
                    bg={background}
                    fg={marked ? theme.paletteSelectionText : theme.textFaint}
                    wrapMode="none"
                    truncate
                  >
                    {activity}
                  </text>
                </box>
              )
            })
          )}
        </box>
      </ModalBody>
    </ModalShell>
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
