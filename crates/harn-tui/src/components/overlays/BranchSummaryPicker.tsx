import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useState } from 'react'

import { clampIndex } from '../../features/models/models'
import { theme } from '../../rendering/theme'
import { calculateModalLayout, ModalBody, ModalHeader, ModalShell } from './ModalShell'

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
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 48,
    preferredHeight: 7,
    minimumWidth: 30,
    minimumHeight: 7,
  })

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
    <ModalShell layout={layout}>
      <ModalHeader title="Summarize branch?" />
      <ModalBody>
        {CHOICES.map((choice, index) => {
          const marked = index === active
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
                {`${marked ? '> ' : '  '}${choice.label}`}
              </text>
            </box>
          )
        })}
      </ModalBody>
    </ModalShell>
  )
}
