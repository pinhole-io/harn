import { useKeyboard, useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'
import { calculateModalLayout, ModalBody, ModalFooter, ModalHeader, ModalShell } from './ModalShell'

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
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 72,
    preferredHeight: 8,
    minimumWidth: 42,
    minimumHeight: 8,
  })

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
    <ModalShell layout={layout}>
      <ModalHeader title="Delete all visible conversations?" />
      <ModalBody>
        <text bg={theme.surface} fg={theme.textMuted} wrapMode="none" truncate>
          This permanently removes their stored history.
        </text>
      </ModalBody>
      <ModalFooter>
        {clearing ? 'Deleting…' : 'Enter or y: delete · Escape or n: cancel'}
      </ModalFooter>
    </ModalShell>
  )
}
