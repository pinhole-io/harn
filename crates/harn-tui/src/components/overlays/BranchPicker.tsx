import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import type { BranchChoice } from '../../features/chat'
import { clampIndex } from '../../features/models/models'
import { theme } from '../../rendering/theme'

export function BranchPicker({
  choices,
  title = 'Branch',
  onClose,
  onSelect,
}: {
  choices: readonly BranchChoice[]
  title?: string
  onClose: () => void
  onSelect: (choice: BranchChoice) => void
}) {
  const dimensions = useTerminalDimensions()
  const [selected, setSelected] = useState(0)
  const active = clampIndex(selected, choices.length)
  const width = Math.max(24, Math.min(72, dimensions.width - 2))
  const height = Math.max(8, Math.min(20, dimensions.height - 2))
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))
  const listHeight = Math.max(3, height - 4)
  const start = Math.max(
    0,
    Math.min(active - Math.floor(listHeight / 2), choices.length - listHeight),
  )
  const shown = choices.slice(start, start + listHeight)

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      onClose()
      return
    }
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      if (choices.length === 0) return
      const delta = key.name === 'up' ? -1 : 1
      setSelected((index) => clampIndex(index + delta, choices.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      const choice = choices[active]
      if (choice) onSelect(choice)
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
        <text fg={theme.text}>{title}</text>
        {shown.map((choice, index) => {
          const row = start + index
          const marked = row === active
          const label = `${choice.active ? '* ' : '  '}${choice.text || choice.id}`
          return (
            <text key={choice.id} fg={marked ? theme.accent : theme.text}>
              {marked ? `> ${label}` : `  ${label}`}
            </text>
          )
        })}
      </box>
    </box>
  )
}
