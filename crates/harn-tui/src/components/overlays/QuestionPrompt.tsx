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
  contentWidth: number
  optionHeights: number[]
  start: number
  end: number
}

type Choice = { value: string; label: string }

/** Text columns inside an option row after horizontal padding. */
const OPTION_PAD = 2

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

function choicesFor(question: InputQuestion): Choice[] {
  if (question.kind === 'select') return question.options
  if (question.kind === 'approval') {
    return [
      { value: 'allow-once', label: 'Allow once' },
      { value: 'allow-session', label: 'Allow for this session' },
      { value: 'allow-project', label: 'Allow for this project' },
      { value: 'deny', label: 'Deny' },
    ]
  }
  return [
    { value: 'true', label: 'Yes' },
    { value: 'false', label: 'No' },
  ]
}

function optionHeight(label: string, contentWidth: number): number {
  const width = Math.max(1, contentWidth - OPTION_PAD)
  return wrappedRows(`  ${label}`, width)
}

/** Pick a contiguous option window that keeps `active` fully visible. */
export function visibleOptionRange(
  heights: readonly number[],
  active: number,
  availableRows: number,
): { start: number; end: number } {
  if (heights.length === 0 || availableRows <= 0) return { start: 0, end: 0 }
  const index = clampIndex(active, heights.length)
  let start = index
  let end = index + 1
  let used = heights[index] ?? 1
  if (used > availableRows) return { start: index, end: index + 1 }

  while (start > 0 || end < heights.length) {
    const before = start > 0 ? (heights[start - 1] ?? 1) : Number.POSITIVE_INFINITY
    const after = end < heights.length ? (heights[end] ?? 1) : Number.POSITIVE_INFINITY
    if (before === Number.POSITIVE_INFINITY && after === Number.POSITIVE_INFINITY) break
    if (before <= after && used + before <= availableRows) {
      start -= 1
      used += before
      continue
    }
    if (after !== Number.POSITIVE_INFINITY && used + after <= availableRows) {
      end += 1
      used += after
      continue
    }
    if (before !== Number.POSITIVE_INFINITY && used + before <= availableRows) {
      start -= 1
      used += before
      continue
    }
    break
  }
  return { start, end }
}

export function questionPromptLayout(
  question: InputQuestion,
  dimensions: TerminalDimensions,
  active = 0,
): QuestionPromptLayout {
  const preferredWidth = question.kind === 'select' ? 100 : 80
  const widthLayout = calculateModalLayout(dimensions, {
    preferredWidth,
    preferredHeight: 1,
  })
  const contentWidth = Math.max(1, widthLayout.contentWidth)
  const promptRows = wrappedRows(question.prompt, contentWidth)
  const options = choicesFor(question)
  const optionHeights =
    question.kind === 'text' ? [] : options.map((option) => optionHeight(option.label, contentWidth))
  const totalOptionRows = optionHeights.reduce((sum, rows) => sum + rows, 0)
  const desiredBodyRows = question.kind === 'text' ? 4 : Math.max(1, totalOptionRows)
  const minimumHeight = question.kind === 'text' ? 9 : 8
  const layout = calculateModalLayout(dimensions, {
    preferredWidth,
    preferredHeight: promptRows + desiredBodyRows + 4,
    minimumHeight,
  })
  const promptHeight = Math.min(promptRows, Math.max(0, layout.contentHeight - 1))
  const bodyHeight = Math.max(0, layout.contentHeight - promptHeight)
  const listHeight = question.kind === 'text' ? bodyHeight : bodyHeight
  const range =
    question.kind === 'text'
      ? { start: 0, end: 0 }
      : visibleOptionRange(optionHeights, active, listHeight)

  return {
    width: layout.width,
    height: layout.height,
    promptHeight,
    listHeight,
    left: layout.left,
    top: layout.top,
    contentWidth: layout.contentWidth,
    optionHeights,
    start: range.start,
    end: range.end,
  }
}

export function QuestionPrompt({ question, onAnswer, onCancel }: QuestionPromptProps) {
  const dimensions = useTerminalDimensions()
  const area = useRef<TextareaRenderable | null>(null)
  const options = choicesFor(question)
  const [selected, setSelected] = useState(
    question.kind === 'boolean' ? (question.defaultValue ? 0 : 1) : 0,
  )
  const active = clampIndex(selected, options.length)
  const { width, height, promptHeight, listHeight, left, top, optionHeights, start, end } =
    questionPromptLayout(question, dimensions, active)
  const layout = {
    width,
    height,
    left,
    top,
    contentWidth: Math.max(0, width - 4),
    contentHeight: Math.max(0, height - 4),
  }
  const shown = options.slice(start, end)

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
        <text bg={theme.surface} fg={theme.text} wrapMode="word">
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
          const rows = optionHeights[row] ?? 1
          return (
            <box
              key={option.value}
              style={{
                backgroundColor: background,
                flexShrink: 0,
                height: rows,
                overflow: 'hidden',
                paddingLeft: 1,
                paddingRight: 1,
                width: '100%',
              }}
            >
              <text
                bg={background}
                fg={marked ? theme.paletteSelectionText : theme.text}
                wrapMode="word"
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
