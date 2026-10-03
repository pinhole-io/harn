import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import { clampIndex } from '../../features/models/models'
import { theme } from '../../rendering/theme'

const CHOICES = [
  { id: 'none', label: 'No summary', summarize: false },
  { id: 'summary', label: 'Summarize', summarize: true },
] as const

/** Ask whether Pi-style branch navigation should summarize the abandoned path. */
export function BranchSummaryPicker({
  onClose,
  onSelect,
}: {
  onClose: () => void
  onSelect: (summarize: boolean) => void
}) {
  const dimensions = useTerminalDimensions()
  const [selected, setSelected] = useState(0)
  const active = clampIndex(selected, CHOICES.length)
  const width = Math.max(30, Math.min(48, dimensions.width - 2))
  const height = 7
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      onClose()
      return
    }
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      const delta = key.name === 'up' ? -1 : 1
      setSelected((index) => clampIndex(index + delta, CHOICES.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      onSelect(CHOICES[active].summarize)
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
        <text fg={theme.text}>Summarize branch?</text>
        {CHOICES.map((choice, index) => (
          <text key={choice.id} fg={index === active ? theme.accent : theme.text}>
            {index === active ? '> ' : '  '}
            {choice.label}
          </text>
        ))}
      </box>
    </box>
  )
}
