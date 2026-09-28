import type { TextareaRenderable } from '@opentui/core'
import { useRef, useState } from 'react'

import { composerHint, composerPlaceholder, composerSize, MODEL_LABEL, meterLabel } from './labels'
import { theme } from './theme'

export function Composer({
  busy,
  status,
  usage,
  onSubmit,
}: {
  busy: boolean
  status: 'connected' | 'offline'
  usage: { prompt: number; cached: number } | null
  onSubmit: (text: string) => void
}) {
  const area = useRef<TextareaRenderable | null>(null)
  const [draft, setDraft] = useState('')
  const [draftKey, setDraftKey] = useState(0)
  const size = composerSize(draft)

  function remember(): void {
    setDraft(area.current?.plainText ?? '')
  }

  function submit(): void {
    if (busy) return
    const text = (area.current?.plainText ?? '').trim()
    if (text === '') return
    onSubmit(text)
    setDraft('')
    setDraftKey((key) => key + 1)
  }

  return (
    <box
      border
      borderColor={theme.border}
      focusedBorderColor={theme.accent}
      title={MODEL_LABEL}
      titleColor={theme.accent}
      bottomTitle={composerHint(busy)}
      bottomTitleAlignment="left"
      style={{
        backgroundColor: theme.canvas,
        flexDirection: 'column',
        flexShrink: 0,
        height: size.box,
        width: '100%',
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
        <text fg={theme.textFaint}>{status}</text>
      </box>
      <textarea
        key={draftKey}
        ref={area}
        focused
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
        onKeyDown={(key) => {
          if (key.ctrl && key.name === '.') key.preventDefault()
        }}
        onSubmit={submit}
      />
    </box>
  )
}
