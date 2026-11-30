import { describe, expect, test } from 'bun:test'

import { type SessionSnapshot, ToolPhase } from '../../gen/harn_pb'
import { activeEntries, branchChoices, sessionFromSnapshot, treeChoices } from './snapshot'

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

  test('tool call and result collapse to one transcript line', () => {
    const snapshot = {
      id: 's',
      version: 1,
      cwd: '/work',
      parentSession: '',
      leafId: 'tr',
      entries: [
        userEntry('u1', '', 'open browser'),
        toolEntry('tc', 'u1', 'enable_headed_browser', ToolPhase.CALL, true, '', '{}'),
        toolEntry('tr', 'tc', 'enable_headed_browser', ToolPhase.RESULT, true, '', '{}'),
      ],
    } as SessionSnapshot
    const session = sessionFromSnapshot(snapshot)
    expect(session.lines).toHaveLength(2)
    expect(session.lines[0]).toMatchObject({ role: 'user', text: 'open browser' })
    expect(session.lines[1]).toMatchObject({
      role: 'tool',
      toolName: 'enable_headed_browser',
      toolState: 'ok',
    })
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

  test('a stored failure stays on the transcript', () => {
    const snapshot = {
      id: 's',
      version: 1,
      cwd: '/work',
      parentSession: '',
      leafId: 'e1',
      entries: [
        userEntry('u1', '', 'survey'),
        {
          id: 'e1',
          parentId: 'u1',
          timestamp: '',
          body: {
            case: 'failure' as const,
            value: { text: 'model down', commandId: 'c1' },
          },
        },
      ],
    } as SessionSnapshot
    expect(sessionFromSnapshot(snapshot).lines).toEqual([
      { role: 'user', text: 'survey' },
      { role: 'error', text: 'model down' },
    ])
  })
})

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

function toolEntry(
  id: string,
  parentId: string,
  name: string,
  phase: ToolPhase,
  ok: boolean,
  error: string,
  args: string,
) {
  return {
    id,
    parentId,
    timestamp: '',
    body: {
      case: 'tool' as const,
      value: { name, phase, ok, error, arguments: args },
    },
  }
}
