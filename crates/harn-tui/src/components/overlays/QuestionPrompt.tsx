import type { TextareaRenderable } from '@opentui/core'
import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useRef, useState } from 'react'

import type { InputQuestion } from '../../features/chat'
import { clampIndex } from '../../features/models/models'
import type { QuestionAnswer } from '../../features/questions/types'
import { theme } from '../../rendering/theme'

export type QuestionPromptProps = {
  question: InputQuestion
  onAnswer: (answer: QuestionAnswer) => void
  onCancel: () => void
}

type TerminalDimensions = {
  width: number
  height: number
}

type QuestionPromptLayout = {
  width: number
  height: number
  promptHeight: number
  listHeight: number
  left: number
  top: number
}

function wrappedRows(text: string, width: number): number {
  const words = text.trim().split(/\s+/)
  let rows = 1
  let used = 0

  for (const word of words) {
    let remaining = Array.from(word).length
    if (used > 0 && used + 1 + remaining <= width) {
      used += 1 + remaining
      continue
    }
    if (used > 0) {
      rows += 1
      used = 0
    }
    while (remaining > width) {
      rows += 1
      remaining -= width
    }
    used = remaining
  }

  return rows
}

export function questionPromptLayout(
  question: InputQuestion,
  dimensions: TerminalDimensions,
): QuestionPromptLayout {
  const width = Math.max(1, Math.min(80, dimensions.width - 2))
  const contentWidth = Math.max(1, width - 4)
  const promptRows = wrappedRows(question.prompt, contentWidth)
  const optionCount =
    question.kind === 'select' ? question.options.length : question.kind === 'approval' ? 4 : 2
  const desiredBodyRows = question.kind === 'text' ? 4 : Math.min(5, optionCount)
  const minimumHeight = question.kind === 'text' ? 9 : 8
  const maximumHeight = Math.max(1, Math.min(16, dimensions.height - 2))
  const height = Math.min(maximumHeight, Math.max(minimumHeight, promptRows + desiredBodyRows + 4))
  const promptHeight = Math.min(promptRows, Math.max(1, height - 5))
  const bodyHeight = Math.max(1, height - promptHeight - 4)
  const listHeight = question.kind === 'text' ? bodyHeight : Math.min(optionCount, bodyHeight)

  return {
    width,
    height,
    promptHeight,
    listHeight,
    left: Math.max(0, Math.floor((dimensions.width - width) / 2)),
    top: Math.max(0, Math.floor((dimensions.height - height) / 2)),
  }
}

export function QuestionPrompt({ question, onAnswer, onCancel }: QuestionPromptProps) {
  const dimensions = useTerminalDimensions()
  const area = useRef<TextareaRenderable | null>(null)
  const options =
    question.kind === 'select'
      ? question.options
      : question.kind === 'approval'
        ? [
            { value: 'allow-once', label: 'Allow once' },
            { value: 'allow-session', label: 'Allow for this session' },
            { value: 'allow-project', label: 'Allow for this project' },
            { value: 'deny', label: 'Deny' },
          ]
        : [
            { value: 'true', label: 'Yes' },
            { value: 'false', label: 'No' },
          ]
  const [selected, setSelected] = useState(
    question.kind === 'boolean' ? (question.defaultValue ? 0 : 1) : 0,
  )
  const active = clampIndex(selected, options.length)
  const { width, height, promptHeight, listHeight, left, top } = questionPromptLayout(
    question,
    dimensions,
  )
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
      } else if (question.kind === 'approval') {
        const [decision, scope] =
          option.value === 'deny'
            ? ['deny', 'once']
            : option.value === 'allow-session'
              ? ['allow', 'session']
              : option.value === 'allow-project'
                ? ['allow', 'project']
                : ['allow', 'once']
        onAnswer({
          case: 'approval',
          value: {
            decision: decision as 'allow' | 'deny',
            scope: scope as 'once' | 'session' | 'project',
          },
        })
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
        <box style={{ flexShrink: 0, height: promptHeight, width: '100%' }}>
          <text fg={theme.text} wrapMode="word" truncate>
            {question.prompt}
          </text>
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
              height: listHeight,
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
              <text
                key={option.value}
                fg={marked ? theme.accent : theme.text}
                wrapMode="none"
                truncate
              >
                {`${marked ? '> ' : '  '}${option.label}`}
              </text>
            )
          })
        )}
      </box>
    </box>
  )
}
