import { describe, expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'

import { parseArgs } from './args'
import { applyView, beginTurn, emptySession, failTurn, viewEvent } from './chat'
import { encodeFrame, FrameDecoder, MAX_FRAME_LEN } from './frame'
import { AgentEventEnvelopeSchema, AgentEventSchema } from './gen/harn_pb'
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

    const tool = envelope('tool', { commandId: 'c1', name: 'shell', arguments: '{"command":"x"}' })
    expect(viewEvent(tool, 'c1')).toEqual({ kind: 'ignore' })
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

function envelope(kind: 'delta' | 'assistant' | 'error' | 'tool', value: Record<string, string>) {
  return create(AgentEventEnvelopeSchema, {
    eventSeq: 1n,
    source: 'server',
    event: create(AgentEventSchema, {
      event: { case: kind, value },
    }),
  })
}
