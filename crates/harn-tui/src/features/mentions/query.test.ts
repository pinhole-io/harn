import { expect, test } from 'bun:test'

import { activeMention, filterMentions, insertMention } from './query'

test('@src prefers a path that starts with the query', () => {
  const rows = filterMentions('src', ['notes/src-old.txt', 'src/main.rs', 'src/'])
  expect(rows[0]?.id).toBe('src/')
  expect(rows.map((row) => row.id)).toContain('src/main.rs')
  expect(rows.findIndex((row) => row.id === 'src/main.rs')).toBeLessThan(
    rows.findIndex((row) => row.id === 'notes/src-old.txt'),
  )
})

test('a file name hit beats a parent-only hit', () => {
  const rows = filterMentions('main', ['notes/main-old/readme.txt', 'lib/main.rs'])
  expect(rows[0]?.id).toBe('lib/main.rs')
  expect(rows[0]?.description).toBe('lib  File')
})

test('a nested path matches its file name or parent', () => {
  const index = ['crates/harn/src/lib.rs']
  expect(filterMentions('lib.rs', index)[0]?.id).toBe('crates/harn/src/lib.rs')
  expect(filterMentions('crates', index)[0]?.id).toBe('crates/harn/src/lib.rs')
})

test('insert keeps the text around the mention', () => {
  const mention = activeMention('see @ma please', 'see @ma'.length)
  expect(mention?.query).toBe('ma')
  if (!mention) return
  const next = insertMention('see @ma please', mention, 'src/main.rs')
  expect(next.text).toBe('see @src/main.rs please')
  expect(next.cursor).toBe('see @src/main.rs'.length)
})
