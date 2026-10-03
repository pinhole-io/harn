import { describe, expect, test } from 'bun:test'

import type { SessionSnapshot } from '../../gen/harn_pb'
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
