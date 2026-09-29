import type { TextareaRenderable } from '@opentui/core'
import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useRef, useState } from 'react'

import type { InputQuestion } from './chat'
import type { QuestionAnswer } from './client'
import { clampIndex } from './models'
import { theme } from './theme'

type QuestionPromptProps = {
  question: InputQuestion
  onAnswer: (answer: QuestionAnswer) => void
  onCancel: () => void
}

export function QuestionPrompt({ question, onAnswer, onCancel }: QuestionPromptProps) {
  const dimensions = useTerminalDimensions()
  const area = useRef<TextareaRenderable | null>(null)
  const options =
    question.kind === 'select'
      ? question.options
      : [
          { value: 'true', label: 'Yes' },
          { value: 'false', label: 'No' },
        ]
  const [selected, setSelected] = useState(
    question.kind === 'boolean' ? (question.defaultValue ? 0 : 1) : 0,
  )
  const active = clampIndex(selected, options.length)
  const width = Math.max(34, Math.min(80, dimensions.width - 2))
  const height = question.kind === 'text' ? Math.max(9, Math.min(16, dimensions.height - 2)) : 8
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))
  const listHeight = Math.max(2, height - 5)
  const start = Math.max(
    0,
    Math.min(active - Math.floor(listHeight / 2), options.length - listHeight),
  )
  const shown = options.slice(start, start + listHeight)

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      onCancel()
      return
    }
    if (question.kind === 'text') return
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      const delta = key.name === 'up' ? -1 : 1
      setSelected((index) => clampIndex(index + delta, options.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      const option = options[active]
      if (!option) return
      if (question.kind === 'boolean') {
        onAnswer({ case: 'boolean', value: option.value === 'true' })
      } else {
        onAnswer({ case: 'select', value: option.value })
      }
    }
  })

  function submitText(): void {
    const value = area.current?.plainText?.trim() ?? ''
    if (value) onAnswer({ case: 'text', value })
  }

  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
        zIndex: 3,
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
        <box style={{ flexShrink: 0, height: 2, width: '100%' }}>
          <text fg={theme.text}>{question.prompt}</text>
        </box>
        {question.kind === 'text' ? (
          <textarea
            ref={area}
            focused
            placeholder="Type an answer"
            placeholderColor={theme.textFaint}
            textColor={theme.text}
            focusedTextColor={theme.text}
            cursorColor={theme.accent}
            wrapMode="word"
            style={{
              flexShrink: 0,
              width: '100%',
              height: Math.max(1, height - 5),
              minHeight: 1,
            }}
            keyBindings={[
              { name: 'return', action: 'submit' },
              { name: 'enter', action: 'submit' },
              { name: 'kpenter', action: 'submit' },
              { name: 'linefeed', action: 'submit' },
              { name: 'return', shift: true, action: 'newline' },
              { name: 'enter', shift: true, action: 'newline' },
              { name: 'kpenter', shift: true, action: 'newline' },
              { name: 'linefeed', shift: true, action: 'newline' },
            ]}
            onSubmit={submitText}
          />
        ) : (
          shown.map((option, index) => {
            const row = start + index
            const marked = row === active
            return (
              <text key={option.value} fg={marked ? theme.accent : theme.text}>
                {marked ? '> ' : '  '}
                {option.label}
              </text>
            )
          })
        )}
      </box>
    </box>
  )
}
