import { statSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { type FiletypeParserOptions, getTreeSitterClient } from '@opentui/core'

const assetsDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../assets')

const GRAMMARS = [
  { filetype: 'rust', aliases: ['rs'], dir: 'rust', wasm: 'tree-sitter-rust.wasm' },
  { filetype: 'python', aliases: ['py'], dir: 'python', wasm: 'tree-sitter-python.wasm' },
] as const

export function codeGrammars(): FiletypeParserOptions[] {
  return GRAMMARS.map((grammar) => ({
    filetype: grammar.filetype,
    aliases: [...grammar.aliases],
    wasm: path.join(assetsDir, grammar.dir, grammar.wasm),
    queries: {
      highlights: [path.join(assetsDir, grammar.dir, 'highlights.scm')],
    },
  }))
}

/** Load grammars that OpenTUI does not ship. JavaScript and TypeScript are already registered. */
export async function enableCodeHighlight(): Promise<void> {
  const grammars = codeGrammars()
  for (const grammar of grammars) {
    statSync(grammar.wasm)
    const highlights = grammar.queries.highlights[0]
    if (!highlights) throw new Error(`${grammar.filetype} highlight query is missing`)
    statSync(highlights)
  }
  const client = getTreeSitterClient()
  await client.initialize()
  for (const grammar of grammars) {
    client.addFiletypeParser(grammar)
    const ready = await client.preloadParser(grammar.filetype)
    if (!ready) throw new Error(`${grammar.filetype} grammar did not load`)
  }
}
