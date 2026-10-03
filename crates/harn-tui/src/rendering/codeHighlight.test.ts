import { expect, test } from 'bun:test'
import { statSync } from 'node:fs'

import { codeGrammars } from './codeHighlight'

test('the extra grammars are on disk', () => {
  const grammars = codeGrammars()
  expect(grammars.map((grammar) => grammar.filetype)).toEqual(['rust', 'python'])
  for (const grammar of grammars) {
    expect(statSync(grammar.wasm).size).toBeGreaterThan(100_000)
    const query = grammar.queries.highlights[0]
    expect(query).toBeString()
    if (!query) continue
    expect(statSync(query).size).toBeGreaterThan(100)
  }
})
