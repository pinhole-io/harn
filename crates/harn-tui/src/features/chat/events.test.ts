import { describe, expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'

import { AgentEventEnvelopeSchema, AgentEventSchema, ToolPhase } from '../../gen/harn_pb'
import { viewEvent } from './events'

describe('view events', () => {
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

    const error = envelope('error', { message: 'turn failed', commandId: 'c1' })
    expect(viewEvent(error, 'c1')).toEqual({ kind: 'error', text: 'turn failed' })
    expect(viewEvent(error, 'other')).toEqual({ kind: 'ignore' })

    const tool = toolEnvelope(ToolPhase.CALL, true, '', '{}', 'other')
    expect(viewEvent(tool, 'c1')).toEqual({ kind: 'ignore' })
  })

  test('a tool call becomes a running tool view', () => {
    const call = toolEnvelope(ToolPhase.CALL, true, '', '{"command":"git status"}')
    expect(viewEvent(call, 'c1')).toEqual({
      kind: 'tool',
      name: 'shell',
      detail: 'git status',
      state: 'run',
    })
  })

  test('apply_patch includes the diff body', () => {
    const patch =
      '*** Begin Patch\n*** Update File: note.txt\n@@\n-a\n+b\n*** End Patch\n'
    const call = toolEnvelope(
      ToolPhase.CALL,
      true,
      '',
      JSON.stringify({ patch }),
      'c1',
      'apply_patch',
    )
    expect(viewEvent(call, 'c1')).toEqual({
      kind: 'tool',
      name: 'apply_patch',
      detail: 'note.txt',
      state: 'run',
      diff: patch.trimEnd(),
    })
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
})

function toolEnvelope(
  phase: ToolPhase,
  ok: boolean,
  error: string,
  argumentsJson: string,
  commandId = 'c1',
  name = 'shell',
) {
  return create(AgentEventEnvelopeSchema, {
    eventSeq: 1n,
    source: 'server',
    event: create(AgentEventSchema, {
      event: {
        case: 'tool',
        value: { commandId, name, phase, ok, error, arguments: argumentsJson },
      },
    }),
  })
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
