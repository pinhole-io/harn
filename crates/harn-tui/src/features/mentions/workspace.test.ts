import { expect, test } from 'bun:test'
import { mkdirSync, mkdtempSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

import { indexWorkspace, loadMentionIndex } from './workspace'

test('a nested file is in the map', () => {
  const root = mkdtempSync(path.join(tmpdir(), 'harn-mentions-deep-'))
  mkdirSync(path.join(root, 'crates', 'harn', 'src'), { recursive: true })
  writeFileSync(path.join(root, 'crates', 'harn', 'src', 'lib.rs'), '')
  const paths = indexWorkspace(root)
  expect(paths).toContain('crates/harn/src/lib.rs')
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
