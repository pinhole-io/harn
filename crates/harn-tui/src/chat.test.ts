import { describe, expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'

import { parseArgs } from './args'
import {
  activeEntries,
  applyView,
  beginTurn,
  branchChoices,
  emptySession,
  failTurn,
  formatToolTime,
  sessionFromSnapshot,
  toolDetail,
  treeChoices,
  viewEvent,
} from './chat'
import { encodeFrame, FrameDecoder, MAX_FRAME_LEN } from './frame'
import {
  AgentEventEnvelopeSchema,
  AgentEventSchema,
  type SessionSnapshot,
  ToolPhase,
} from './gen/harn_pb'
import { formatLine, logFilePath } from './log'

describe('frames', () => {
  test('one frame round-trips', () => {
    const payload = new TextEncoder().encode('hi')
    const frames = new FrameDecoder().push(encodeFrame(payload))
    expect(frames).toHaveLength(1)
    expect(new TextDecoder().decode(frames[0])).toBe('hi')
  })

  test('a split frame assembles', () => {
    const frame = encodeFrame(new TextEncoder().encode('hello'))
    const decoder = new FrameDecoder()
    expect(decoder.push(frame.slice(0, 3))).toHaveLength(0)
    const frames = decoder.push(frame.slice(3))
    expect(new TextDecoder().decode(frames[0])).toBe('hello')
  })

  test('two frames in one chunk', () => {
    const first = encodeFrame(new TextEncoder().encode('a'))
    const second = encodeFrame(new TextEncoder().encode('b'))
    const chunk = new Uint8Array(first.byteLength + second.byteLength)
    chunk.set(first)
    chunk.set(second, first.byteLength)
    const frames = new FrameDecoder().push(chunk)
    expect(frames.map((frame) => new TextDecoder().decode(frame))).toEqual(['a', 'b'])
  })

  test('an oversized frame is rejected', () => {
    const prefix = new Uint8Array(4)
    new DataView(prefix.buffer).setUint32(0, MAX_FRAME_LEN + 1, true)
    expect(() => new FrameDecoder().push(prefix)).toThrow('frame too large')
  })
})

describe('view', () => {
  test('only this turn is shown', () => {
    const delta = envelope('delta', { text: 'Hi', commandId: 'c1' })
    expect(viewEvent(delta, 'c1')).toEqual({ kind: 'delta', text: 'Hi' })
    expect(viewEvent(delta, 'other')).toEqual({ kind: 'ignore' })

    const reply = envelope('assistant', { text: 'Hi', commandId: 'c1' })
    expect(viewEvent(reply, 'c1')).toEqual({ kind: 'assistant', text: 'Hi' })

    const counted = create(AgentEventEnvelopeSchema, {
      eventSeq: 1n,
      source: 'server',
      event: create(AgentEventSchema, {
        event: {
          case: 'assistant',
          value: { text: 'Hi', commandId: 'c1', promptTokens: 12400, cachedTokens: 8200 },
        },
      }),
    })
    expect(viewEvent(counted, 'c1')).toEqual({
      kind: 'assistant',
      text: 'Hi',
      usage: { prompt: 12400, cached: 8200 },
    })

    const error = envelope('error', { message: 'turn failed' })
    expect(viewEvent(error, 'c1')).toEqual({ kind: 'error', text: 'turn failed' })

    const tool = toolEnvelope(ToolPhase.CALL, true, '', '{}', 'other')
    expect(viewEvent(tool, 'c1')).toEqual({ kind: 'ignore' })
  })

  test('a pending input request becomes a typed question', () => {
    const request = create(AgentEventEnvelopeSchema, {
      eventSeq: 2n,
      source: 'server',
      event: create(AgentEventSchema, {
        event: {
          case: 'inputRequest',
          value: {
            commandId: 'c1',
            requestId: 'r1',
            prompt: 'Pick a color',
            question: {
              case: 'select',
              value: {
                options: [
                  { value: 'red', label: 'Red' },
                  { value: 'blue', label: 'Blue' },
                ],
              },
            },
          },
        },
      }),
    })
    expect(viewEvent(request, 'c1')).toEqual({
      kind: 'question',
      question: {
        requestId: 'r1',
        prompt: 'Pick a color',
        kind: 'select',
        options: [
          { value: 'red', label: 'Red' },
          { value: 'blue', label: 'Blue' },
        ],
      },
    })
    expect(viewEvent(request, 'other')).toEqual({ kind: 'ignore' })
    expect(applyView(beginTurn(emptySession(), 'choose'), viewEvent(request, 'c1'))).toEqual({
      session: beginTurn(emptySession(), 'choose'),
      done: false,
    })
  })

  test('text and boolean requests keep their typed answers', () => {
    const text = create(AgentEventEnvelopeSchema, {
      event: create(AgentEventSchema, {
        event: {
          case: 'inputRequest',
          value: {
            commandId: 'c1',
            requestId: 'text-1',
            prompt: 'Explain',
            question: { case: 'text', value: {} },
          },
        },
      }),
    })
    const boolean = create(AgentEventEnvelopeSchema, {
      event: create(AgentEventSchema, {
        event: {
          case: 'inputRequest',
          value: {
            commandId: 'c1',
            requestId: 'bool-1',
            prompt: 'Continue?',
            question: { case: 'boolean', value: { defaultValue: true } },
          },
        },
      }),
    })
    expect(viewEvent(text, 'c1')).toEqual({
      kind: 'question',
      question: { requestId: 'text-1', prompt: 'Explain', kind: 'text' },
    })
    expect(viewEvent(boolean, 'c1')).toEqual({
      kind: 'question',
      question: {
        requestId: 'bool-1',
        prompt: 'Continue?',
        kind: 'boolean',
        defaultValue: true,
      },
    })
  })

  test('a tool call sits between the messages', () => {
    const call = viewEvent(toolEnvelope(ToolPhase.CALL, true, '', '{"command":"git status"}'), 'c1')
    expect(call).toEqual({ kind: 'tool', name: 'shell', detail: 'git status', state: 'run' })
    let session = applyView(beginTurn(emptySession(), 'commit'), call).session
    const done = applyView(session, viewEvent(toolEnvelope(ToolPhase.RESULT, true, '', '{}'), 'c1'))
    session = done.session
    const reply = applyView(session, { kind: 'assistant', text: 'Committed.' })
    expect(
      reply.session.lines.map((line) => `${line.role}:${line.toolName ?? ''}:${line.text}`),
    ).toEqual(['user::commit', 'tool:shell:git status', 'assistant::Committed.'])
    expect(reply.session.lines[1]?.toolState).toBe('ok')
  })

  test('a finished tool shows how long it ran', () => {
    const call = viewEvent(toolEnvelope(ToolPhase.CALL, true, '', '{"path":"Cargo.toml"}'), 'c1')
    const session = applyView(beginTurn(emptySession(), 'look'), call, 1_000).session
    const done = applyView(
      session,
      viewEvent(toolEnvelope(ToolPhase.RESULT, true, '', '{}'), 'c1'),
      1_120,
    )
    expect(done.session.lines[1]?.toolMs).toBe(120)
    expect(formatToolTime(84)).toBe('84ms')
    expect(formatToolTime(1_200)).toBe('1.2s')
    expect(formatToolTime(12_000)).toBe('12s')
  })

  test('a blocked tool shows the reason and hides file text', () => {
    expect(toolDetail('{"path":"note.txt","content":"secret body"}')).toBe('note.txt')
    const call = viewEvent(
      toolEnvelope(ToolPhase.CALL, false, '', '{"command":"git reset --hard"}'),
      'c1',
    )
    let session = applyView(beginTurn(emptySession(), 'reset'), call).session
    session = applyView(
      session,
      viewEvent(toolEnvelope(ToolPhase.BLOCKED, false, 'destructive command', '{}'), 'c1'),
    ).session
    expect(session.lines[1]).toMatchObject({
      role: 'tool',
      toolName: 'shell',
      toolState: 'fail',
      text: 'git reset --hard · destructive command',
    })
    expect(session.busy).toBe(true)
  })

  test('a tool starts the next thought', () => {
    let session = beginTurn(emptySession(), 'try again')
    session = applyView(session, { kind: 'reasoning', text: 'Now I should actu' }).session
    session = applyView(session, { kind: 'delta', text: 'Fact: zero means no event' }).session
    session = applyView(
      session,
      viewEvent(toolEnvelope(ToolPhase.CALL, true, '', '{"path":"proto/harn.proto"}'), 'c1'),
    ).session
    session = applyView(session, { kind: 'reasoning', text: 'ally call' }).session
    session = applyView(session, { kind: 'reasoning', text: ' the tool' }).session
    expect(session.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:try again',
      'reasoning:Now I should actu',
      'assistant:Fact: zero means no event',
      'tool:proto/harn.proto',
      'reasoning:ally call the tool',
    ])
  })

  test('text after a tool is a new reply', () => {
    let session = beginTurn(emptySession(), 'look')
    session = applyView(session, { kind: 'delta', text: 'I will look bef' }).session
    session = applyView(
      session,
      viewEvent(toolEnvelope(ToolPhase.CALL, true, '', '{"path":"."}'), 'c1'),
      1_000,
    ).session
    session = applyView(session, { kind: 'delta', text: 'ore' }).session
    expect(session.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:look',
      'assistant:I will look bef',
      'tool:.',
      'assistant:ore',
    ])
  })

  test('deltas grow one assistant line', () => {
    let session = beginTurn(emptySession(), 'hello')
    session = applyView(session, { kind: 'delta', text: 'Hi' }).session
    session = applyView(session, { kind: 'delta', text: ' there' }).session
    const done = applyView(session, {
      kind: 'assistant',
      text: 'Hi there',
      usage: { prompt: 1500, cached: 0 },
    })
    expect(done.done).toBe(true)
    expect(done.session.busy).toBe(false)
    expect(done.session.usage).toEqual({ prompt: 1500, cached: 0 })
    expect(done.session.lines.map((line) => line.text)).toEqual(['hello', 'Hi there'])
  })

  test('reasoning grows one line and stays ahead of the reply', () => {
    let session = beginTurn(emptySession(), 'hello')
    const thinking = applyView(session, { kind: 'reasoning', text: 'Look ' }).session
    const more = applyView(thinking, { kind: 'reasoning', text: 'again' }).session
    expect(more.sawDelta).toBe(false)
    expect(more.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:hello',
      'reasoning:Look again',
    ])
    const done = applyView(more, { kind: 'assistant', text: 'Hi' })
    expect(done.session.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:hello',
      'reasoning:Look again',
      'assistant:Hi',
    ])
    const late = applyView(done.session, { kind: 'reasoning', text: ' more' }).session
    expect(late.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:hello',
      'reasoning:Look again',
      'assistant:Hi',
      'reasoning: more',
    ])
  })

  test('a reply without deltas is shown once', () => {
    const done = applyView(beginTurn(emptySession(), 'hello'), { kind: 'assistant', text: 'Hi' })
    expect(done.session.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:hello',
      'assistant:Hi',
    ])
  })

  test('an error ends the turn', () => {
    const session = failTurn(beginTurn(emptySession(), 'hello'), 'turn failed')
    expect(session.busy).toBe(false)
    expect(session.lines[1]).toEqual({ role: 'error', text: 'turn failed' })
  })
})

describe('session snapshot', () => {
  test('an empty branch marker is not shown in the transcript', () => {
    const snapshot = {
      id: 's',
      version: 1,
      cwd: '/work',
      parentSession: '',
      leafId: 'branch',
      entries: [
        userEntry('u1', '', 'one'),
        assistantEntry('a1', 'u1', 'first', ''),
        {
          id: 'branch',
          parentId: 'a1',
          timestamp: '',
          body: {
            case: 'branchSummary' as const,
            value: { fromId: 'a1', summary: '' },
          },
        },
      ],
    } as SessionSnapshot

    expect(sessionFromSnapshot(snapshot).lines.map((line) => line.text)).toEqual(['one', 'first'])
  })

  test('the active path drops a side branch and keeps every user choice', () => {
    const snapshot = {
      id: 's',
      version: 1,
      cwd: '/work',
      parentSession: '',
      leafId: 'a2',
      entries: [
        userEntry('u1', '', 'one'),
        assistantEntry('a1', 'u1', 'first', ''),
        userEntry('u2', 'a1', 'two'),
        assistantEntry('a2', 'u2', 'second', 'think'),
        userEntry('u3', 'u1', 'side'),
      ],
    } as SessionSnapshot
    expect(activeEntries(snapshot).map((entry) => entry.id)).toEqual(['u1', 'a1', 'u2', 'a2'])
    const session = sessionFromSnapshot(snapshot)
    expect(session.lines.map((line) => `${line.role}:${line.text}`)).toEqual([
      'user:one',
      'assistant:first',
      'user:two',
      'reasoning:think',
      'assistant:second',
    ])
    expect(branchChoices(snapshot)).toEqual([
      { id: 'u1', text: 'one', active: true },
      { id: 'u2', text: 'two', active: true },
      { id: 'u3', text: 'side', active: false },
    ])
    expect(treeChoices(snapshot).map((choice) => choice.text)).toEqual([
      'one',
      'assistant: first',
      'two',
      'assistant: second',
      'side',
    ])
  })
})

describe('log', () => {
  test('a prompt field is omitted', () => {
    const line = formatLine('info', 'submit', {
      commandId: 'c1',
      prompt: 'secret words',
    })
    expect(line.includes('commandId=c1')).toBe(true)
    expect(line.includes('secret words')).toBe(false)
    expect(line.includes('prompt=')).toBe(false)
  })

  test('the file lives under the harn home', () => {
    expect(logFilePath({ HARN_HOME: '/tmp/harn-home' })).toBe('/tmp/harn-home/logs/tui.log')
  })
})

describe('args', () => {
  test('the default url is loopback', () => {
    expect(parseArgs([]).url).toBe('http://127.0.0.1:4097')
    expect(parseArgs(['--url', 'http://127.0.0.1:5000/']).url).toBe('http://127.0.0.1:5000')
  })
})

function toolEnvelope(
  phase: ToolPhase,
  ok: boolean,
  error: string,
  argumentsJson: string,
  commandId = 'c1',
) {
  return create(AgentEventEnvelopeSchema, {
    eventSeq: 1n,
    source: 'server',
    event: create(AgentEventSchema, {
      event: {
        case: 'tool',
        value: { commandId, name: 'shell', phase, ok, error, arguments: argumentsJson },
      },
    }),
  })
}

function userEntry(id: string, parentId: string, text: string) {
  return { id, parentId, timestamp: '', body: { case: 'user' as const, value: { text } } }
}

function assistantEntry(id: string, parentId: string, text: string, reasoning: string) {
  return {
    id,
    parentId,
    timestamp: '',
    body: {
      case: 'assistant' as const,
      value: { text, model: '', thinking: '', reasoning },
    },
  }
}

function envelope(kind: 'delta' | 'assistant' | 'error', value: Record<string, string>) {
  return create(AgentEventEnvelopeSchema, {
    eventSeq: 1n,
    source: 'server',
    event: create(AgentEventSchema, {
      event: { case: kind, value },
    }),
  })
}
