import { type ReactNode, useEffect, useState } from 'react'

import type { Line, Role } from './chat'
import { useStreamFade } from './streamFade'
import { theme } from './theme'
import { thinkingFrame } from './thinking'

const THINKING_MS = 400

export function Transcript({
  lines,
  thinking,
  streaming,
}: {
  lines: Line[]
  thinking: boolean
  streaming: boolean
}) {
  const dots = useThinkingDots(thinking || streaming)
  const live = streaming ? lines.length - 1 : -1
  return (
    <scrollbox
      stickyScroll
      stickyStart="bottom"
      contentOptions={{ paddingLeft: 1, paddingRight: 1 }}
      style={{ flexGrow: 1, minHeight: 0, width: '100%' }}
    >
      {lines.map((line, index) => (
        <Message key={`${index}-${line.role}`} line={line} streaming={index === live} dots={dots} />
      ))}
      {thinking ? (
        <text fg={theme.textFaint} wrapMode="word">
          <span fg={theme.reasoning}>💭</span> thinking{dots}
        </text>
      ) : null}
    </scrollbox>
  )
}

function Message({ line, streaming, dots }: { line: Line; streaming: boolean; dots: string }) {
  if (line.role === 'reasoning') {
    return (
      <box style={{ flexDirection: 'column', flexShrink: 0, width: '100%' }}>
        <text fg={theme.textFaint} wrapMode="word">
          <span fg={theme.reasoning}>💭</span> thinking{streaming ? dots : ''}
        </text>
        <Indent>
          <Body text={line.text} streaming={streaming} fg={theme.reasoning} />
        </Indent>
      </box>
    )
  }
  return (
    <box
      style={{
        flexDirection: 'column',
        flexShrink: 0,
        width: '100%',
      }}
    >
      <text fg={roleColor(line.role)}>● {roleName(line.role)}</text>
      <Indent>
        <Body text={line.text} streaming={streaming && line.role === 'assistant'} fg={theme.text} />
      </Indent>
    </box>
  )
}

function Body({ text, streaming, fg }: { text: string; streaming: boolean; fg: string }) {
  const shown = visible(text)
  const fade = useStreamFade(shown, streaming, fg)
  if (!fade.active || fade.chunks.length === 0) {
    return (
      <text fg={fg} wrapMode="word">
        {shown}
      </text>
    )
  }
  return (
    <text wrapMode="word">
      {fade.head ? <span fg={fg}>{fade.head}</span> : null}
      {fade.chunks.map((chunk) => (
        <span key={chunk.key} fg={chunk.fg}>
          {chunk.text}
        </span>
      ))}
    </text>
  )
}

function Indent({ children }: { children: ReactNode }) {
  return (
    <box style={{ flexDirection: 'row', flexShrink: 0, width: '100%' }}>
      <box style={{ flexShrink: 0, width: 2 }}>
        <text>{' '.repeat(2)}</text>
      </box>
      <box style={{ flexGrow: 1, minWidth: 0 }}>{children}</box>
    </box>
  )
}

function roleName(role: Role): string {
  if (role === 'user') return 'you'
  if (role === 'assistant') return 'harn'
  if (role === 'reasoning') return 'thinking'
  return 'error'
}

function roleColor(role: Role): string {
  if (role === 'user') return theme.user
  if (role === 'assistant') return theme.agent
  if (role === 'reasoning') return theme.reasoning
  return theme.error
}

function visible(text: string): string {
  return text.replace(/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/g, ' ')
}

function useThinkingDots(active: boolean): string {
  const [tick, setTick] = useState(0)
  useEffect(() => {
    if (!active) {
      setTick(0)
      return
    }
    const timer = setInterval(() => {
      setTick((current) => current + 1)
    }, THINKING_MS)
    return () => clearInterval(timer)
  }, [active])
  return thinkingFrame(tick)
}
