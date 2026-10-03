import { expect, test } from 'bun:test'
import { create, toBinary } from '@bufbuild/protobuf'

import {
  ConversationListSchema,
  ConversationRefSchema,
  ConversationSnapshotSchema,
  ConversationSummarySchema,
  ConversationVisibility,
} from '../gen/harn_pb'
import {
  clearConversations,
  createConversation,
  fetchConversation,
  listConversations,
} from './queries'

test('conversation queries decode responses', async () => {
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
  const previous = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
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
    return new Response(toBinary(ConversationSnapshotSchema, snapshot))
  }) as typeof fetch
  try {
    await expect(listConversations('http://localhost:3000')).resolves.toEqual(
      create(ConversationListSchema, { conversations: [summary] }),
    )
    await expect(createConversation('http://localhost:3000')).resolves.toEqual(ref)
    await expect(clearConversations('http://localhost:3000')).resolves.toBeUndefined()
    await expect(fetchConversation('http://localhost:3000', 'abc')).resolves.toEqual(snapshot)
  } finally {
    globalThis.fetch = previous
  }
})
