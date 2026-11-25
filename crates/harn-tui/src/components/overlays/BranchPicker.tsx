import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import type { BranchChoice } from '../../features/chat'
import { clampIndex } from '../../features/models/models'
import { sanitizeTerminalText } from '../../rendering/terminalText'
import { theme } from '../../rendering/theme'
import {
  calculateModalLayout,
  ModalBody,
  ModalHeader,
  ModalShell,
  modalBodyRows,
} from './ModalShell'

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
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 72,
    preferredHeight: 20,
    minimumWidth: 24,
    minimumHeight: 8,
  })
  const listHeight = modalBodyRows(layout, 1)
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
    <ModalShell layout={layout}>
      <ModalHeader title={sanitizeTerminalText(title)} />
      <ModalBody>
        {shown.map((choice, index) => {
          const row = start + index
          const marked = row === active
          const label = sanitizeTerminalText(
            `${choice.active ? '* ' : '  '}${choice.text || choice.id}`,
          )
          const background = marked ? theme.paletteSelection : theme.surface
          return (
            <box
              key={choice.id}
              style={{
                backgroundColor: background,
                flexShrink: 0,
                height: 1,
                overflow: 'hidden',
                paddingLeft: 1,
                paddingRight: 1,
                width: '100%',
              }}
            >
              <text
                bg={background}
                fg={marked ? theme.paletteSelectionText : theme.text}
                wrapMode="none"
                truncate
              >
                {marked ? `> ${label}` : `  ${label}`}
              </text>
            </box>
          )
        })}
      </ModalBody>
    </ModalShell>
  )
}
