import {
  BoxRenderable,
  CodeRenderable,
  getTreeSitterClient,
  type MarkdownOptions,
} from '@opentui/core'
import { type ReactNode, useEffect, useState } from 'react'

import { formatToolTime, type Line, type Role } from '../../features/chat'
import { prepareMarkdown, splitStream } from '../../rendering/markdown'
import { reasoningStyle, replyStyle } from '../../rendering/markdownStyle'
import { useStreamFade } from '../../rendering/streamFade'
import { sanitizeTerminalText } from '../../rendering/terminalText'
import { theme } from '../../rendering/theme'
import { thinkingFrame } from '../../rendering/thinking'
import { liveStreamIndex } from './liveStream'

const THINKING_MS = 400

const tableOptions = {
  borders: true,
  borderColor: theme.textFaint,
  borderStyle: 'rounded',
  cellPaddingX: 1,
  cellPaddingY: 0,
  outerBorder: true,
  style: 'grid',
  widthMode: 'full',
  wrapMode: 'word',
} as const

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
  const live = liveStreamIndex(lines, streaming)
  return (
    <scrollbox
      stickyScroll
      stickyStart="bottom"
      contentOptions={{ paddingLeft: 1, paddingRight: 1 }}
      style={{ flexGrow: 1, minHeight: 0, width: '100%' }}
    >
      {lines.map((line, index) => (
        <box
          key={`${index}-${line.role}`}
          style={{ flexDirection: 'column', flexShrink: 0, width: '100%' }}
        >
          {stepBreak(lines[index - 1]?.role, line.role) ? <text> </text> : null}
          <Message line={line} streaming={index === live} dots={dots} />
        </box>
      ))}
      {thinking ? (
        <text fg={theme.textFaint} wrapMode="word">
          <span fg={theme.reasoning}>💭</span> thinking{dots}
        </text>
      ) : null}
    </scrollbox>
  )
}

/** A tool stays with the step above it. A thought or a reply starts a new step. */
function stepBreak(prev: Role | undefined, role: Role): boolean {
  if (!prev || role === 'tool') return false
  return prev !== role
}

function Message({ line, streaming, dots }: { line: Line; streaming: boolean; dots: string }) {
  if (line.role === 'tool') {
    const failed = line.toolState === 'fail'
    const ink = failed ? theme.error : theme.textFaint
    return (
      <box style={{ flexDirection: 'column', flexShrink: 0, width: '100%' }}>
        <text fg={ink} wrapMode="word">
          {'  · '}
          <span fg={failed ? theme.error : theme.textMuted}>
            {toolLineName(line.toolName, line.toolOwner)}
          </span>
          {line.text ? `  ${line.text}` : ''}
          {line.toolMs === undefined ? '' : `  ${formatToolTime(line.toolMs)}`}
        </text>
        {line.toolDiff ? (
          <Indent>
            <ToolDiff text={line.toolDiff} />
          </Indent>
        ) : null}
      </box>
    )
  }
  if (line.role === 'reasoning') {
    return (
      <box style={{ flexDirection: 'column', flexShrink: 0, width: '100%' }}>
        <text fg={theme.textFaint} wrapMode="word">
          <span fg={theme.reasoning}>💭</span> thinking{streaming ? dots : ''}
        </text>
        <Indent>
          <Markdown text={line.text} streaming={streaming} fg={theme.textFaint} kind="reasoning" />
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
        {line.role === 'assistant' ? (
          <Markdown text={line.text} streaming={streaming} fg={theme.text} kind="reply" />
        ) : (
          <Body text={line.text} streaming={false} fg={theme.text} />
        )}
      </Indent>
    </box>
  )
}

function paintCode(
  token: Parameters<NonNullable<MarkdownOptions['renderNode']>>[0],
  context: Parameters<NonNullable<MarkdownOptions['renderNode']>>[1],
) {
  if (token.type !== 'code') return
  const renderable = context.defaultRender()
  if (!(renderable instanceof CodeRenderable)) return renderable
  renderable.marginTop = 0
  renderable.marginBottom = 0
  renderable.bg = theme.codeSurface
  const panel = new BoxRenderable(renderable.ctx, {
    width: '100%',
    flexShrink: 0,
    backgroundColor: theme.codeSurface,
    border: true,
    borderStyle: 'rounded',
    borderColor: theme.textFaint,
    paddingLeft: 1,
    paddingRight: 1,
    title: fenceLang(token.lang),
    titleColor: theme.textMuted,
  })
  panel.add(renderable)
  return panel
}

function fenceLang(lang: string | undefined): string | undefined {
  const name = lang?.trim().split(/\s+/, 1)[0]
  return name ? name : undefined
}

function Markdown({
  text,
  streaming,
  fg,
  kind,
}: {
  text: string
  streaming: boolean
  fg: string
  kind: 'reply' | 'reasoning'
}) {
  const shown = visible(text)
  if (!streaming) return <MarkdownBlock content={prepareMarkdown(shown)} fg={fg} kind={kind} />
  const parts = splitStream(shown)
  const settled = parts.settled.length > 0 ? prepareMarkdown(parts.settled) : ''
  return (
    <box style={{ flexDirection: 'column', flexShrink: 0, width: '100%' }}>
      {settled ? <MarkdownBlock content={settled} fg={fg} kind={kind} /> : null}
      {parts.tail?.kind === 'code' ? (
        <StreamCode
          body={parts.tail.body}
          fg={fg}
          gap={settled.length > 0}
          lang={parts.tail.lang}
        />
      ) : null}
      {parts.tail?.kind === 'prose' && parts.tail.text.length > 0 ? (
        <text
          fg={fg}
          wrapMode="word"
          style={{ flexShrink: 0, marginTop: settled ? 1 : 0, width: '100%' }}
        >
          {parts.tail.text}
        </text>
      ) : null}
    </box>
  )
}

function MarkdownBlock({
  content,
  fg,
  kind,
}: {
  content: string
  fg: string
  kind: 'reply' | 'reasoning'
}) {
  return (
    <markdown
      content={content}
      fg={fg}
      syntaxStyle={kind === 'reasoning' ? reasoningStyle() : replyStyle()}
      streaming={false}
      conceal
      concealCode={false}
      internalBlockMode="top-level"
      tableOptions={tableOptions}
      treeSitterClient={getTreeSitterClient()}
      renderNode={paintCode}
      width="100%"
    />
  )
}

/** Fence text stays in one panel. The markdown preview is what reflows the view. */
function StreamCode({
  body,
  lang,
  fg,
  gap,
}: {
  body: string
  lang: string
  fg: string
  gap: boolean
}) {
  const title = fenceLang(lang)
  return (
    <box
      title={title}
      titleColor={theme.textMuted}
      style={{
        backgroundColor: theme.codeSurface,
        border: true,
        borderColor: theme.textFaint,
        borderStyle: 'rounded',
        flexShrink: 0,
        marginTop: gap ? 1 : 0,
        paddingLeft: 1,
        paddingRight: 1,
        width: '100%',
      }}
    >
      <text fg={fg} wrapMode="word" style={{ flexShrink: 0, width: '100%' }}>
        {body.length > 0 ? body : ' '}
      </text>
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

function ToolDiff({ text }: { text: string }) {
  return (
    <box
      style={{
        flexDirection: 'column',
        flexShrink: 0,
        width: '100%',
        backgroundColor: theme.codeSurface,
        border: true,
        borderStyle: 'rounded',
        borderColor: theme.textFaint,
        paddingLeft: 1,
        paddingRight: 1,
      }}
    >
      {text.split('\n').map((row, index) => (
        <text key={`${index}-${row.slice(0, 24)}`} fg={diffColor(row)} wrapMode="none">
          {row.length === 0 ? ' ' : visible(row)}
        </text>
      ))}
    </box>
  )
}

function diffColor(line: string): string {
  if (line.startsWith('***')) return theme.diffHeader
  if (line.startsWith('@@')) return theme.accent
  if (line.startsWith('+')) return theme.diffAdd
  if (line.startsWith('-')) return theme.diffRemove
  return theme.textFaint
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

/** Child tools carry an owner. A main-thread tool does not. */
export function toolLineName(name: string | undefined, owner: string | undefined): string {
  const tool = sanitizeTerminalText(name?.trim() || 'tool')
  const label = sanitizeTerminalText(owner?.trim() ?? '')
  return label ? `${label} · ${tool}` : tool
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
  return sanitizeTerminalText(text)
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
