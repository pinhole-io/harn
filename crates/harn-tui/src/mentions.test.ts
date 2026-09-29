import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import {
  activeMention,
  filterMentions,
  indexWorkspace,
  insertMention,
  loadMentionIndex,
} from './mentions'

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

test('insert keeps the text around the mention', () => {
  const mention = activeMention('see @ma please', 'see @ma'.length)
  expect(mention?.query).toBe('ma')
  if (!mention) return
  const next = insertMention('see @ma please', mention, 'src/main.rs')
  expect(next.text).toBe('see @src/main.rs please')
  expect(next.cursor).toBe('see @src/main.rs'.length)
})

test('a nested file is in the map', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-mentions-deep-'))
  mkdirSync(path.join(root, 'crates', 'harn', 'src'), { recursive: true })
  writeFileSync(path.join(root, 'crates', 'harn', 'src', 'lib.rs'), '')
  const paths = indexWorkspace(root)
  expect(paths).toContain('crates/harn/src/lib.rs')
  const rows = filterMentions('lib.rs', paths)
  expect(rows[0]?.id).toBe('crates/harn/src/lib.rs')
  expect(filterMentions('crates', paths).some((row) => row.id === 'crates/harn/src/lib.rs')).toBe(
    true,
  )
})

test('an empty server directory does not index the TUI process', () => {
  expect(loadMentionIndex('')).toEqual([])
  expect(loadMentionIndex('   ')).toEqual([])
})

test('the walk skips junk directories and symlinks', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-mentions-'))
  mkdirSync(path.join(root, 'src'), { recursive: true })
  writeFileSync(path.join(root, 'src', 'main.rs'), 'fn main() {}\n')
  mkdirSync(path.join(root, 'node_modules', 'pkg'), { recursive: true })
  writeFileSync(path.join(root, 'node_modules', 'pkg', 'index.js'), '')
  symlinkSync(path.join(root, 'src'), path.join(root, 'link'))
  const paths = indexWorkspace(root)
  expect(paths).toContain('src/')
  expect(paths).toContain('src/main.rs')
  expect(paths.some((item) => item.includes('node_modules'))).toBe(false)
  expect(paths.some((item) => item === 'link' || item.startsWith('link/'))).toBe(false)
})
