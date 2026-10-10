import { describe, expect, test } from 'bun:test'

import { applyView, beginTurn, failTurn } from './reducer'
import { emptySession, type View } from './types'

describe('chat reducer', () => {
  test('a pending input request does not alter the session', () => {
    const session = beginTurn(emptySession(), 'choose')
    const view: View = {
      kind: 'question',
      question: {
        requestId: 'r1',
        prompt: 'Pick a color',
        kind: 'select',
        options: [{ value: 'red', label: 'Red' }],
      },
    }
    expect(applyView(session, view)).toEqual({ session, done: false })
  })

  test('a tool call sits between the messages', () => {
    let session = applyView(
      beginTurn(emptySession(), 'commit'),
      tool('shell', 'git status', 'run'),
    ).session
    session = applyView(session, tool('shell', '', 'ok')).session
    const reply = applyView(session, { kind: 'assistant', text: 'Committed.' })
    expect(
      reply.session.lines.map((line) => `${line.role}:${line.toolName ?? ''}:${line.text}`),
    ).toEqual(['user::commit', 'tool:shell:git status', 'assistant::Committed.'])
    expect(reply.session.lines[1]?.toolState).toBe('ok')
  })

  test('a finished tool shows how long it ran', () => {
    const session = applyView(
      beginTurn(emptySession(), 'look'),
      tool('shell', 'Cargo.toml', 'run'),
      1_000,
    ).session
    const done = applyView(session, tool('shell', '', 'ok'), 1_120)
    expect(done.session.lines[1]?.toolMs).toBe(120)
  })

  test('apply_patch keeps the diff after the result', () => {
    const patch = '*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n*** End Patch'
    let session = applyView(
      beginTurn(emptySession(), 'edit'),
      { kind: 'tool', name: 'apply_patch', detail: 'a.rs', state: 'run', diff: patch },
      1_000,
    ).session
    session = applyView(session, { kind: 'tool', name: 'apply_patch', detail: '', state: 'ok' }, 1_050)
      .session
    expect(session.lines[1]).toMatchObject({
      role: 'tool',
      toolName: 'apply_patch',
      toolState: 'ok',
      text: 'a.rs',
      toolDiff: patch,
      toolMs: 50,
    })
  })

  test('a blocked tool shows the reason', () => {
    let session = applyView(
      beginTurn(emptySession(), 'reset'),
      tool('shell', 'git reset --hard', 'run'),
    ).session
    session = applyView(session, tool('shell', 'destructive command', 'fail')).session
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
    session = applyView(session, tool('shell', 'proto/harn.proto', 'run')).session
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
    session = applyView(session, tool('shell', '.', 'run'), 1_000).session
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
    const session = beginTurn(emptySession(), 'hello')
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
    const done = applyView(beginTurn(emptySession(), 'hello'), {
      kind: 'assistant',
      text: 'Hi',
    })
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

function tool(name: string, detail: string, state: 'run' | 'ok' | 'fail'): View {
  return { kind: 'tool', name, detail, state }
}
