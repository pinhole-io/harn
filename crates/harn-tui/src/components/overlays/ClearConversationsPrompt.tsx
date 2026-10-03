import { useKeyboard, useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'

export function ClearConversationsPrompt({
  clearing,
  onCancel,
  onConfirm,
}: {
  clearing: boolean
  onCancel: () => void
  onConfirm: () => void
}) {
  const dimensions = useTerminalDimensions()
  const width = Math.max(42, Math.min(72, dimensions.width - 2))
  const height = 8
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))

  useKeyboard((key) => {
    if (key.eventType === 'release' || clearing) return
    if (key.name === 'escape' || key.name === 'esc' || key.name === 'n') {
      key.preventDefault()
      onCancel()
      return
    }
    if (
      key.name === 'return' ||
      key.name === 'enter' ||
      key.name === 'linefeed' ||
      key.name === 'y'
    ) {
      key.preventDefault()
      onConfirm()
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
        zIndex: 12,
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
        <text fg={theme.text}>Delete all visible conversations?</text>
        <text fg={theme.textMuted}>This permanently removes their stored history.</text>
        <text fg={theme.textFaint}>
          {clearing ? 'Deleting…' : 'Enter or y: delete · Escape or n: cancel'}
        </text>
      </box>
    </box>
  )
}
