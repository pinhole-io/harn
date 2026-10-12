import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import { theme } from '../../rendering/theme'
import { ModalFrame } from './ModalFrame'
import {
  isEnterKey,
  isEscapeKey,
  isKeyboardRelease,
  movePickerIndex,
  pickerMovement,
  wrapPickerIndex,
} from './pickerNavigation'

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
  const active = wrapPickerIndex(selected, CHOICES.length)
  const width = Math.max(30, Math.min(48, dimensions.width - 2))
  const height = 7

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
      setSelected((index) => movePickerIndex(index, CHOICES.length, movement))
      return
    }
    if (isEnterKey(key.name)) {
      key.preventDefault()
      onSelect(CHOICES[active].summarize)
    }
  })

  return (
    <ModalFrame
      dimensions={dimensions}
      width={width}
      height={height}
      panelStyle={{ border: true, borderColor: theme.border, padding: 1 }}
    >
      <text fg={theme.text}>Summarize branch?</text>
      {CHOICES.map((choice, index) => (
        <text key={choice.id} fg={index === active ? theme.accent : theme.text}>
          {index === active ? '> ' : '  '}
          {choice.label}
        </text>
      ))}
    </ModalFrame>
  )
}
