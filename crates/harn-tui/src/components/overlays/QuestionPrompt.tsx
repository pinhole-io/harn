import type { TextareaRenderable } from '@opentui/core'
import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useRef, useState } from 'react'

import type { InputQuestion } from '../../features/chat'
import { clampIndex } from '../../features/models/models'
import type { QuestionAnswer } from '../../features/questions/types'
import { theme } from '../../rendering/theme'
import { calculateModalLayout, ModalShell, type TerminalDimensions } from './ModalShell'

export type QuestionPromptProps = {
  question: InputQuestion
  onAnswer: (answer: QuestionAnswer) => void
  onCancel: () => void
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
  const lineWidth = Math.max(1, width)
  let rows = 0

  for (const line of text.split('\n')) {
    const words = line.trim().split(/\s+/).filter(Boolean)
    let lineRows = 1
    let used = 0

    for (const word of words) {
      let remaining = Bun.stringWidth(word)
      if (used > 0 && used + 1 + remaining <= lineWidth) {
        used += 1 + remaining
        continue
      }
      if (used > 0) {
        lineRows += 1
        used = 0
      }
      while (remaining > lineWidth) {
        lineRows += 1
        remaining -= lineWidth
      }
      used = remaining
    }
    rows += lineRows
  }

  return Math.max(1, rows)
}

export function questionPromptLayout(
  question: InputQuestion,
  dimensions: TerminalDimensions,
): QuestionPromptLayout {
  const widthLayout = calculateModalLayout(dimensions, {
    preferredWidth: 80,
    preferredHeight: 1,
  })
  const contentWidth = Math.max(1, widthLayout.contentWidth)
  const promptRows = wrappedRows(question.prompt, contentWidth)
  const optionCount =
    question.kind === 'select' ? question.options.length : question.kind === 'approval' ? 4 : 2
  const desiredBodyRows = question.kind === 'text' ? 4 : Math.min(5, optionCount)
  const minimumHeight = question.kind === 'text' ? 9 : 8
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 80,
    preferredHeight: Math.min(16, promptRows + desiredBodyRows + 4),
    minimumHeight,
  })
  const promptHeight = Math.min(promptRows, Math.max(0, layout.contentHeight - 1))
  const bodyHeight = Math.max(0, layout.contentHeight - promptHeight)
  const listHeight = question.kind === 'text' ? bodyHeight : Math.min(optionCount, bodyHeight)

  return {
    width: layout.width,
    height: layout.height,
    promptHeight,
    listHeight,
    left: layout.left,
    top: layout.top,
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
  const layout = {
    width,
    height,
    left,
    top,
    contentWidth: Math.max(0, width - 4),
    contentHeight: Math.max(0, height - 4),
  }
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
    <ModalShell layout={layout}>
      <box style={{ flexShrink: 0, height: promptHeight, overflow: 'hidden', width: '100%' }}>
        <text bg={theme.surface} fg={theme.text} wrapMode="word" truncate>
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
            minHeight: 0,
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
          const background = marked ? theme.paletteSelection : theme.surface
          return (
            <box
              key={option.value}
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
                {`${marked ? '> ' : '  '}${option.label}`}
              </text>
            </box>
          )
        })
      )}
    </ModalShell>
  )
}
