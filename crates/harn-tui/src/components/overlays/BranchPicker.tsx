import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import type { BranchChoice } from '../../features/chat'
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
  const active = wrapPickerIndex(selected, choices.length)
  const width = Math.max(24, Math.min(72, dimensions.width - 2))
  const height = Math.max(8, Math.min(20, dimensions.height - 2))
  const listHeight = Math.max(3, height - 4)
  const { start, end } = centeredListWindow(active, choices.length, listHeight)
  const shown = choices.slice(start, end)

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
      if (choices.length === 0) return
      setSelected((index) => movePickerIndex(index, choices.length, movement))
      return
    }
    if (isEnterKey(key.name)) {
      key.preventDefault()
      const choice = choices[active]
      if (choice) onSelect(choice)
    }
  })

  return (
    <ModalFrame
      dimensions={dimensions}
      width={width}
      height={height}
      panelStyle={{ border: true, borderColor: theme.border, padding: 1 }}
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
    </ModalFrame>
  )
}
