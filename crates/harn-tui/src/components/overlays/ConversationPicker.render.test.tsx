import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'
import { testRender } from '@opentui/react/test-utils'
import { act } from 'react'

import {
  ConversationOrigin,
  ConversationSummarySchema,
  ConversationVisibility,
} from '../../gen/harn_pb'
import { ConversationPicker } from './ConversationPicker'

function summary(index: number, origin = ConversationOrigin.USER) {
  return create(ConversationSummarySchema, {
    id: index.toString(16).padStart(8, '0'),
    preview: `Conversation ${index}`,
    updatedAt: '2026-09-29T18:00:00.000Z',
    createdAt: '2026-09-29T17:00:00.000Z',
    cwd: '/work',
    entryCount: 2,
    leafId: '',
    visibility: ConversationVisibility.USER,
    origin,
  })
}

test('conversation heading, filter, search, and list use separate rows', async () => {
  const summaries = [
    ...Array.from({ length: 12 }, (_, index) => summary(index)),
    summary(100, ConversationOrigin.DISPATCHER),
  ]
  const view = await testRender(
    <ConversationPicker
      summaries={summaries}
      currentId=""
      runningIds={new Set()}
      onClose={() => undefined}
      onSelect={() => undefined}
    />,
    { width: 100, height: 30 },
  )

  try {
    await view.flush()
    const rows = view.captureCharFrame().split('\n')
    const heading = rows.findIndex((row) => row.includes('Conversations'))
    const filter = rows.findIndex((row) => row.includes('Filter: [User created]'))
    const search = rows.findIndex((row) => row.includes('Search conversations'))
    const firstItem = rows.findIndex((row) => row.includes('Conversation 0'))

    expect(filter).toBe(heading + 1)
    expect(search).toBe(filter + 1)
    expect(firstItem).toBe(search + 1)
    expect(rows[filter]).not.toContain('Filter:a[User')
    expect(view.captureCharFrame()).not.toContain('Conversation 8')

    act(() => view.mockInput.pressTab())
    await view.flush()
    const backgroundFrame = view.captureCharFrame()
    expect(backgroundFrame).toContain('Filter: User created  [Background]')
    expect(backgroundFrame).toContain('Conversation 100')
    expect(backgroundFrame).not.toContain('Filter:aUser')
  } finally {
    act(() => view.renderer.destroy())
  }
})
