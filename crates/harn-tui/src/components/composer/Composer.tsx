import {
  createHostClipboard,
  decodePasteBytes,
  type HostClipboardService,
  type TextareaRenderable,
} from '@opentui/core'
import { usePaste } from '@opentui/react'
import { useEffect, useRef, useState } from 'react'

import {
  type ImageAttachment,
  imageAttachment,
  imageLabel,
  inspectImage,
  MAX_IMAGE_BYTES,
  MAX_IMAGE_COUNT,
} from '../../features/attachments'
import { slashPending } from '../../features/commands/catalog'
import {
  type ContextWindowSource,
  composerHint,
  composerPlaceholder,
  composerSize,
  composerStatus,
  meterLabel,
  modelTitle,
} from '../../rendering/labels'
import { theme } from '../../rendering/theme'

export function Composer({
  busy,
  blocked,
  model,
  thinking,
  agentStatus,
  status,
  usage,
  contextTokens,
  catalogStatus = 'ready',
  prefillImages,
  slash = false,
  mention = false,
  onDraft,
  prefill,
  onSlashKey,
  onSlashEnter,
  onMentionKey,
  onMentionEnter,
  onSubmit,
  onNotice,
}: {
  busy: boolean
  blocked: boolean
  model: string
  thinking: string
  agentStatus: string
  status: 'connected' | 'offline'
  usage: { prompt: number; cached: number } | null
  contextTokens?: number | null
  catalogStatus?: ContextWindowSource
  prefillImages?: ImageAttachment[]
  slash?: boolean
  mention?: boolean
  onDraft?: (text: string, cursor: number) => void
  prefill?: string | null
  onSlashKey?: (key: 'up' | 'down' | 'esc') => void
  onSlashEnter?: () => string | false
  onMentionKey?: (key: 'up' | 'down' | 'esc') => void
  onMentionEnter?: () => { text: string; cursor: number } | false
  onSubmit: (text: string, images: ImageAttachment[], mode: 'submit' | 'queue' | 'steer') => void
  onNotice?: (text: string) => void
}) {
  const area = useRef<TextareaRenderable | null>(null)
  const clipboard = useRef<HostClipboardService | null>(null)
  const [draft, setDraft] = useState('')
  const [draftKey, setDraftKey] = useState(0)
  const [attachments, setAttachments] = useState<ImageAttachment[]>([])
  const size = composerSize(draft, attachments.length)

  useEffect(() => {
    if (prefill === undefined || !area.current) return
    area.current.setText(prefill ?? '')
    area.current.cursorOffset = prefill?.length ?? 0
    setDraft(prefill ?? '')
    onDraft?.(prefill ?? '', prefill?.length ?? 0)
    setAttachments(prefillImages ?? [])
  }, [prefill, prefillImages])

  useEffect(() => {
    return () => {
      void clipboard.current?.dispose()
    }
  }, [])

  usePaste((event) => {
    const mimeType = event.metadata?.mimeType?.toLowerCase() ?? ''
    const detected = inspectImage(event.bytes)
    if (!mimeType.startsWith('image/') && !detected) return
    event.preventDefault()
    addImage(event.bytes)
  })

  function addImage(data: Uint8Array): void {
    if (attachments.length >= MAX_IMAGE_COUNT) {
      onNotice?.('too many images')
      return
    }
    const totalBytes = attachments.reduce((total, image) => total + image.data.byteLength, 0)
    if (totalBytes + data.byteLength > MAX_IMAGE_BYTES) {
      onNotice?.('image is too large')
      return
    }
    const image = imageAttachment(data, `pasted-image-${attachments.length + 1}`)
    if (!image) {
      onNotice?.('invalid image')
      return
    }
    setAttachments((current) => [...current, image])
  }

  async function pasteFromClipboard(): Promise<void> {
    try {
      clipboard.current ??= createHostClipboard({
        maxReadBytes: MAX_IMAGE_BYTES,
      })
      const result = await clipboard.current.read({
        preferredTypes: ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'text/plain'],
        selection: 'clipboard',
      })
      if (result.status === 'limit-exceeded') {
        onNotice?.('image is too large')
        return
      }
      if (result.status !== 'read') return
      if (result.representation.mimeType === 'text/plain') {
        area.current?.insertText(decodePasteBytes(result.representation.bytes))
        remember()
        return
      }
      addImage(result.representation.bytes)
    } catch {
      onNotice?.('clipboard read failed')
    }
  }

  function remember(): void {
    const text = area.current?.plainText ?? ''
    const cursor = area.current?.cursorOffset ?? text.length
    setDraft(text)
    onDraft?.(text, cursor)
  }

  function clearDraft(): void {
    setDraft('')
    setAttachments([])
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

  function submit(mode: 'submit' | 'queue' | 'steer' = busy ? 'queue' : 'submit'): void {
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
    if (text === '' && attachments.length === 0) return
    onSubmit(text, attachments, mode)
    clearDraft()
  }

  return (
    <box
      border
      borderColor={theme.border}
      focusedBorderColor={theme.accent}
      title={modelTitle(model, thinking, agentStatus)}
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
          height: attachments.length > 0 ? 1 : 0,
          flexShrink: 0,
          width: '100%',
        }}
      >
        {attachments.length > 0 ? (
          <text fg={theme.textFaint}>{attachments.map(imageLabel).join('  ')}</text>
        ) : null}
      </box>
      <box
        style={{
          backgroundColor: theme.canvas,
          height: 1,
          position: 'absolute',
          right: 1,
          top: -1,
        }}
      >
        <text fg={theme.textFaint}>
          {meterLabel(usage?.prompt, usage?.cached, model, contextTokens, catalogStatus)}
        </text>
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
          if (blocked) {
            key.preventDefault()
            return
          }
          if (busy && key.ctrl && (key.name === 'return' || key.name === 'enter')) {
            key.preventDefault()
            submit('steer')
            return
          }
          if (key.name === 'tab' || (key.ctrl && key.name === '.')) key.preventDefault()
          if (key.ctrl && key.name === 'v') {
            key.preventDefault()
            void pasteFromClipboard()
            return
          }
          if (
            key.name === 'backspace' &&
            draft === '' &&
            attachments.length > 0 &&
            !key.ctrl &&
            !key.meta
          ) {
            key.preventDefault()
            setAttachments((current) => current.slice(0, -1))
            return
          }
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
        onSubmit={() => submit()}
      />
    </box>
  )
}
