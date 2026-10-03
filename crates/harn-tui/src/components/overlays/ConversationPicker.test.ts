import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'
import { ConversationSummarySchema, ConversationVisibility } from '../../gen/harn_pb'
import { filterConversations } from './ConversationPicker'

function summary(id: string, preview: string) {
  return create(ConversationSummarySchema, {
    id,
    preview,
    updatedAt: '2026-09-29T18:00:00.000Z',
    createdAt: '2026-09-29T17:00:00.000Z',
    cwd: '/work',
    entryCount: 2,
    leafId: '',
    visibility: ConversationVisibility.USER,
  })
}

test('conversation search matches preview and short ids', () => {
  const conversations = [summary('aaaa1111', 'Fix the stream'), summary('bbbb2222', 'Plan release')]
  expect(filterConversations(conversations, 'stream').map((item) => item.id)).toEqual(['aaaa1111'])
  expect(filterConversations(conversations, 'bbbb')).toEqual([conversations[1]])
  expect(filterConversations(conversations, '  ')).toEqual(conversations)
})
