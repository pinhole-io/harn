import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'
import {
  ConversationOrigin,
  ConversationSummarySchema,
  ConversationVisibility,
} from '../../gen/harn_pb'
import { conversationFilterLabel, filterConversations } from './ConversationPicker'

function summary(
  id: string,
  preview: string,
  origin: ConversationOrigin = ConversationOrigin.USER,
) {
  return create(ConversationSummarySchema, {
    id,
    preview,
    updatedAt: '2026-09-29T18:00:00.000Z',
    createdAt: '2026-09-29T17:00:00.000Z',
    cwd: '/work',
    entryCount: 2,
    leafId: '',
    visibility: ConversationVisibility.USER,
    origin,
  })
}

test('conversation search matches preview and short ids', () => {
  const conversations = [summary('aaaa1111', 'Fix the stream'), summary('bbbb2222', 'Plan release')]
  expect(filterConversations(conversations, 'stream').map((item) => item.id)).toEqual(['aaaa1111'])
  expect(filterConversations(conversations, 'bbbb')).toEqual([conversations[1]])
  expect(filterConversations(conversations, '  ')).toEqual(conversations)
})

test('conversation filter separates user and dispatcher conversations', () => {
  const user = summary('aaaa1111', 'Interactive work')
  const background = summary('bbbb2222', 'Scheduled work', ConversationOrigin.DISPATCHER)
  const conversations = [user, background]

  expect(filterConversations(conversations, '')).toEqual([user])
  expect(filterConversations(conversations, '', 'background')).toEqual([background])
})

test('filter labels keep a stable width across views', () => {
  const labels = [conversationFilterLabel('user'), conversationFilterLabel('background')]

  expect(labels[0]).toHaveLength(labels[1].length)
  expect(labels).toEqual([
    'Filter: [User created]  Background  (Tab)',
    'Filter: User created  [Background]  (Tab)',
  ])
})
