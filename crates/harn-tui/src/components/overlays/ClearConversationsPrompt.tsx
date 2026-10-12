import { useKeyboard, useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'
import { ModalFrame } from './ModalFrame'
import { isEnterKey, isEscapeKey, isKeyboardRelease } from './pickerNavigation'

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

  useKeyboard((key) => {
    if (isKeyboardRelease(key.eventType) || clearing) return
    if (isEscapeKey(key.name) || key.name === 'n') {
      key.preventDefault()
      onCancel()
      return
    }
    if (isEnterKey(key.name) || key.name === 'y') {
      key.preventDefault()
      onConfirm()
    }
  })

  return (
    <ModalFrame
      dimensions={dimensions}
      width={width}
      height={height}
      zIndex={12}
      panelStyle={{ border: true, borderColor: theme.border, padding: 1 }}
    >
      <text fg={theme.text}>Delete all visible conversations?</text>
      <text fg={theme.textMuted}>This permanently removes their stored history.</text>
      <text fg={theme.textFaint}>
        {clearing ? 'Deleting…' : 'Enter or y: delete · Escape or n: cancel'}
      </text>
    </ModalFrame>
  )
}
