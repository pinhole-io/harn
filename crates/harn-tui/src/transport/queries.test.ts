import { afterEach, beforeEach, expect, test } from 'bun:test'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { create, fromBinary, toBinary } from '@bufbuild/protobuf'

import {
  ConfigUpdateResultSchema,
  ConfigViewSchema,
  ConversationListSchema,
  ConversationRefSchema,
  ConversationSnapshotSchema,
  ConversationSummarySchema,
  ConversationVisibility,
  CoreConfigUpdateSchema,
  PluginConfigDescriptorSchema,
  PluginEnableUpdateSchema,
  PluginSettingUpdateSchema,
} from '../gen/harn_pb'
import {
  clearConversations,
  createConversation,
  fetchConfig,
  fetchConversation,
  focusConversation,
  listConversations,
  listSchedules,
  updateCoreConfig,
  updatePluginEnabled,
  updatePluginSetting,
  updateSchedule,
} from './queries'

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
    if (request.method === 'PUT' && request.url.endsWith('/v1/conversations/abc/focus')) {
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
    await expect(focusConversation('http://localhost:3000', 'abc')).resolves.toBeUndefined()
    await expect(fetchConversation('http://localhost:3000', 'abc')).resolves.toEqual(snapshot)
  } finally {
    globalThis.fetch = previous
  }
})

test('plugin config queries decode and encode typed values', async () => {
  const view = create(ConfigViewSchema, {
    plugins: [create(PluginConfigDescriptorSchema, { id: 'porque', enabled: true })],
  })
  const result = create(ConfigUpdateResultSchema, { saved: true, restartRequired: true })
  const previous = globalThis.fetch
  let updateBody = new Uint8Array()
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    if (request.method === 'GET') return new Response(toBinary(ConfigViewSchema, view))
    updateBody = new Uint8Array(await request.arrayBuffer())
    return new Response(toBinary(ConfigUpdateResultSchema, result))
  }) as typeof fetch
  try {
    await expect(fetchConfig('http://localhost:3000')).resolves.toEqual(view)
    await expect(
      updatePluginSetting('http://localhost:3000', 'porque', 'consolidation_enabled', {
        case: 'boolean',
        value: true,
      }),
    ).resolves.toEqual(result)
    const update = fromBinary(PluginSettingUpdateSchema, updateBody)
    expect(update.pluginId).toBe('porque')
    expect(update.key).toBe('consolidation_enabled')
    expect(update.value?.value).toEqual({ case: 'boolean', value: true })
  } finally {
    globalThis.fetch = previous
  }
})

test('core config query puts skip approvals to the core route', async () => {
  const result = create(ConfigUpdateResultSchema, { saved: true, restartRequired: true })
  const previous = globalThis.fetch
  let path = ''
  let updateBody = new Uint8Array()
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    path = `${request.method} ${new URL(request.url).pathname}`
    updateBody = new Uint8Array(await request.arrayBuffer())
    return new Response(toBinary(ConfigUpdateResultSchema, result))
  }) as typeof fetch
  try {
    await expect(
      updateCoreConfig('http://localhost:3000', { skipApprovals: true }),
    ).resolves.toEqual(result)
    expect(path).toBe('PUT /v1/config/core')
    expect(fromBinary(CoreConfigUpdateSchema, updateBody).skipApprovals).toBe(true)
    await updateCoreConfig('http://localhost:3000', {
      coordination: 'orchestrate',
      maxParallelAgents: 4,
    })
    const swarm = fromBinary(CoreConfigUpdateSchema, updateBody)
    expect(swarm.coordination).toBe('orchestrate')
    expect(swarm.maxParallelAgents).toBe(4)
  } finally {
    globalThis.fetch = previous
  }
})

test('plugin enable query puts the id and flag', async () => {
  const result = create(ConfigUpdateResultSchema, { saved: true, restartRequired: true })
  const previous = globalThis.fetch
  let path = ''
  let updateBody = new Uint8Array()
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    path = `${request.method} ${new URL(request.url).pathname}`
    updateBody = new Uint8Array(await request.arrayBuffer())
    return new Response(toBinary(ConfigUpdateResultSchema, result))
  }) as typeof fetch
  try {
    await expect(updatePluginEnabled('http://localhost:3000', 'porque', false)).resolves.toEqual(
      result,
    )
    expect(path).toBe('PUT /v1/config/plugins')
    const update = fromBinary(PluginEnableUpdateSchema, updateBody)
    expect(update.pluginId).toBe('porque')
    expect(update.enabled).toBe(false)
  } finally {
    globalThis.fetch = previous
  }
})

test('schedule queries use JSON management routes', async () => {
  const scheduled = {
    id: 'daily-review',
    name: 'Daily review',
    status: 'scheduled',
    schedule: { kind: 'interval', start_ms: 1_760_000_000_000, interval_ms: 60_000 },
    next_run_at_ms: 1_760_000_000_000,
    last_started_at_ms: null,
    last_conversation_id: null,
    last_error: null,
  }
  const calls: Array<{ method: string; path: string }> = []
  const previous = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    const request = new Request(input, init)
    calls.push({ method: request.method, path: new URL(request.url).pathname })
    return Response.json(request.method === 'GET' ? { schedules: [scheduled] } : scheduled)
  }) as typeof fetch
  try {
    await expect(listSchedules('http://localhost:3000')).resolves.toHaveLength(1)
    await expect(
      updateSchedule('http://localhost:3000', 'daily-review', 'pause'),
    ).resolves.toMatchObject({ id: 'daily-review', status: 'scheduled' })
    await expect(
      updateSchedule('http://localhost:3000', 'daily-review', 'resume'),
    ).resolves.toMatchObject({ id: 'daily-review' })
    await expect(
      updateSchedule('http://localhost:3000', 'daily-review', 'cancel'),
    ).resolves.toMatchObject({ id: 'daily-review' })
    expect(calls).toEqual([
      { method: 'GET', path: '/v1/schedules' },
      { method: 'POST', path: '/v1/schedules/daily-review/pause' },
      { method: 'POST', path: '/v1/schedules/daily-review/resume' },
      { method: 'DELETE', path: '/v1/schedules/daily-review' },
    ])
  } finally {
    globalThis.fetch = previous
  }
})
