import { afterEach, beforeEach, expect, test } from 'bun:test'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { create, fromBinary, toBinary } from '@bufbuild/protobuf'

import { CommandAckSchema, UiCommandSchema } from '../gen/harn_pb'
import { submit } from './commands'

const homes: string[] = []
const previousHome = process.env.HARN_HOME

beforeEach(() => {
  const home = mkdtempSync(path.join(tmpdir(), 'harn-token-'))
  homes.push(home)
  writeFileSync(path.join(home, 'server.token'), `${'ab'.repeat(32)}\n`, { mode: 0o600 })
  process.env.HARN_HOME = home
})

afterEach(() => {
  if (previousHome === undefined) delete process.env.HARN_HOME
  else process.env.HARN_HOME = previousHome
  for (const home of homes.splice(0)) rmSync(home, { recursive: true, force: true })
})

test('command client uses encoded scoped paths and decodes responses', async () => {
  const ack = create(CommandAckSchema, { accepted: true, commandId: 'command' })
  const requests: Request[] = []
  const previous = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    requests.push(request)
    return new Response(toBinary(CommandAckSchema, ack))
  }) as typeof fetch
  try {
    await expect(submit('http://localhost:3000', 'abc:def', 'hello')).resolves.toEqual(ack)
    expect(requests.map((request) => request.url)).toContain(
      'http://localhost:3000/v1/conversations/abc%3Adef/command',
    )
    expect(requests[0]?.headers.get('authorization')).toBe(`Bearer ${'ab'.repeat(32)}`)
  } finally {
    globalThis.fetch = previous
  }
})

test('submit encodes pasted image bytes and metadata', async () => {
  const previous = globalThis.fetch
  let requestBody = new Uint8Array()
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    requestBody = new Uint8Array(await request.arrayBuffer())
    return new Response(toBinary(CommandAckSchema, create(CommandAckSchema, { accepted: true })))
  }) as typeof fetch
  try {
    await submit('http://localhost:3000', 'abc', 'look', [
      { data: new Uint8Array([137, 80, 78, 71]), mediaType: 'image/png', filename: 'a.png' },
    ])
    const command = fromBinary(UiCommandSchema, requestBody)
    expect(command.command.case).toBe('submit')
    if (command.command.case !== 'submit') throw new Error('submit command missing')
    expect(command.command.value.text).toBe('look')
    expect(command.command.value.images).toHaveLength(1)
    expect(command.command.value.images[0]).toMatchObject({
      data: new Uint8Array([137, 80, 78, 71]),
      mediaType: 'image/png',
      filename: 'a.png',
    })
  } finally {
    globalThis.fetch = previous
  }
})
