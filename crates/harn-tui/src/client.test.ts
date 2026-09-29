import { expect, test } from 'bun:test'
import { create, toBinary } from '@bufbuild/protobuf'
import {
  clearConversations,
  createConversation,
  fetchConversation,
  listConversations,
  submit,
} from './client'
import {
  CommandAckSchema,
  ConversationListSchema,
  ConversationRefSchema,
  ConversationSnapshotSchema,
  ConversationSummarySchema,
  ConversationVisibility,
} from './gen/harn_pb'

test('conversation client uses encoded scoped paths and decodes responses', async () => {
  const summary = create(ConversationSummarySchema, {
    id: 'abc',
    cwd: '/work',
    createdAt: '2026-09-29T17:00:00.000Z',
    updatedAt: '2026-09-29T18:00:00.000Z',
    preview: 'hello',
    entryCount: 1,
    visibility: ConversationVisibility.USER,
  })
  const snapshot = create(ConversationSnapshotSchema, { summary })
  const ref = create(ConversationRefSchema, {
    id: 'new-id',
    visibility: ConversationVisibility.USER,
  })
  const ack = create(CommandAckSchema, { accepted: true, commandId: 'command' })
  const requests: Request[] = []
  const previous = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    requests.push(request)
    if (request.method === 'GET' && request.url.endsWith('/v1/conversations')) {
      return new Response(
        toBinary(
          ConversationListSchema,
          create(ConversationListSchema, { conversations: [summary] }),
        ),
      )
    }
    if (request.method === 'POST' && request.url.endsWith('/v1/conversations')) {
      return new Response(toBinary(ConversationRefSchema, ref))
    }
    if (request.method === 'DELETE' && request.url.endsWith('/v1/conversations')) {
      return new Response(null, { status: 204 })
    }
    if (request.url.includes('/v1/conversations/abc%3Adef')) {
      return new Response(toBinary(CommandAckSchema, ack))
    }
    return new Response(toBinary(ConversationSnapshotSchema, snapshot))
  }) as typeof fetch
  try {
    await expect(listConversations('http://localhost:3000')).resolves.toEqual(
      create(ConversationListSchema, { conversations: [summary] }),
    )
    await expect(createConversation('http://localhost:3000')).resolves.toEqual(ref)
    await expect(clearConversations('http://localhost:3000')).resolves.toBeUndefined()
    await expect(fetchConversation('http://localhost:3000', 'abc')).resolves.toEqual(snapshot)
    await expect(submit('http://localhost:3000', 'abc:def', 'hello')).resolves.toEqual(ack)
    expect(requests.map((request) => request.url)).toContain(
      'http://localhost:3000/v1/conversations/abc%3Adef/command',
    )
  } finally {
    globalThis.fetch = previous
  }
})
