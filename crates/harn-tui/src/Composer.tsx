import type { TextareaRenderable } from '@opentui/core'
import { useEffect, useRef, useState } from 'react'

import {
  composerHint,
  composerPlaceholder,
  composerSize,
  composerStatus,
  meterLabel,
  modelTitle,
} from './labels'
import { slashPending } from './slash'
import { theme } from './theme'

export function Composer({
  busy,
  blocked,
  model,
  thinking,
  status,
  usage,
  slash = false,
  mention = false,
  onDraft,
  prefill,
  onSlashKey,
  onSlashEnter,
  onMentionKey,
  onMentionEnter,
  onSubmit,
}: {
  busy: boolean
  blocked: boolean
  model: string
  thinking: string
  status: 'connected' | 'offline'
  usage: { prompt: number; cached: number } | null
  slash?: boolean
  mention?: boolean
  onDraft?: (text: string, cursor: number) => void
  prefill?: string | null
  onSlashKey?: (key: 'up' | 'down' | 'esc') => void
  onSlashEnter?: () => string | false
  onMentionKey?: (key: 'up' | 'down' | 'esc') => void
  onMentionEnter?: () => { text: string; cursor: number } | false
  onSubmit: (text: string) => void
}) {
  const area = useRef<TextareaRenderable | null>(null)
  const [draft, setDraft] = useState('')
  const [draftKey, setDraftKey] = useState(0)
  const size = composerSize(draft)

  useEffect(() => {
    if (prefill === undefined || !area.current) return
    area.current.setText(prefill ?? '')
    area.current.cursorOffset = prefill?.length ?? 0
    setDraft(prefill ?? '')
    onDraft?.(prefill ?? '', prefill?.length ?? 0)
  }, [prefill])

  function remember(): void {
    const text = area.current?.plainText ?? ''
    const cursor = area.current?.cursorOffset ?? text.length
    setDraft(text)
    onDraft?.(text, cursor)
  }

  function clearDraft(): void {
    setDraft('')
    onDraft?.('', 0)
    setDraftKey((key) => key + 1)
  }

  function stage(text: string, cursor = text.length): void {
    const input = area.current
    if (!input) return
    input.setText(text)
    input.cursorOffset = cursor
    setDraft(text)
    onDraft?.(text, cursor)
  }

  function submit(): void {
    if (busy) return
    if (slash) {
      const next = onSlashEnter?.() ?? false
      if (!next) return
      stage(next)
      return
    }
    if (mention) {
      const next = onMentionEnter?.() ?? false
      if (!next) return
      stage(next.text, next.cursor)
      return
    }
    const text = (area.current?.plainText ?? '').trim()
    if (text === '') return
    onSubmit(text)
    clearDraft()
  }

  return (
    <box
      border
      borderColor={theme.border}
      focusedBorderColor={theme.accent}
      title={modelTitle(model, thinking)}
      titleColor={theme.accent}
      bottomTitle={slashPending(draft) && !busy ? 'Enter run' : composerHint(busy)}
      bottomTitleAlignment="left"
      style={{
        backgroundColor: theme.canvas,
        flexDirection: 'column',
        flexShrink: 0,
        height: size.box,
        width: '100%',
        zIndex: 2,
      }}
    >
      <box
        style={{
          backgroundColor: theme.canvas,
          height: 1,
          position: 'absolute',
          right: 1,
          top: -1,
        }}
      >
        <text fg={theme.textFaint}>{meterLabel(usage?.prompt, usage?.cached)}</text>
      </box>
      <box
        style={{
          backgroundColor: theme.canvas,
          height: 1,
          position: 'absolute',
          right: 1,
          bottom: -1,
        }}
      >
        <text fg={theme.textFaint}>{composerStatus(status)}</text>
      </box>
      <textarea
        key={draftKey}
        ref={area}
        focused={!blocked}
        placeholder={composerPlaceholder(busy)}
        placeholderColor={theme.textFaint}
        textColor={theme.text}
        focusedTextColor={theme.text}
        cursorColor={theme.accent}
        wrapMode="word"
        style={{ width: '100%', height: size.content, minHeight: 1 }}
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
        onContentChange={remember}
        onCursorChange={remember}
        onKeyDown={(key) => {
          if (blocked || key.name === 'tab' || (key.ctrl && key.name === '.')) key.preventDefault()
          const pickerKey = slash ? onSlashKey : mention ? onMentionKey : undefined
          if (!pickerKey) return
          if (key.name === 'up' || key.name === 'down') {
            key.preventDefault()
            pickerKey(key.name)
          }
          if (key.name === 'escape' || key.name === 'esc') {
            key.preventDefault()
            pickerKey('esc')
          }
        }}
        onSubmit={submit}
      />
    </box>
  )
}
