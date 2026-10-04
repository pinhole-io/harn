import { expect, test } from 'bun:test'

import { HerdrReporter } from './herdr'

const ENV = {
  HERDR_BIN_PATH: '/usr/bin/herdr',
  HERDR_ENV: '1',
  HERDR_PANE_ID: 'w1:p1',
}

test('outside Herdr all reports are no-ops', async () => {
  const calls: string[][] = []
  const reporter = new HerdrReporter({}, async (argv) => {
    calls.push([...argv])
    return true
  })

  await reporter.report({ state: 'idle', url: 'http://127.0.0.1:4097' })
  await reporter.release()

  expect(calls).toEqual([])
})

test('a conversation report includes state and resume argv', async () => {
  const calls: string[][] = []
  const reporter = new HerdrReporter(ENV, async (argv) => {
    calls.push([...argv])
    return true
  })

  await reporter.report({
    state: 'blocked',
    conversationId: '18f4a2',
    message: 'Approval required',
    url: 'http://127.0.0.1:5000',
  })

  expect(calls).toHaveLength(1)
  const call = calls[0] ?? []
  expect(call).toContain('report-agent')
  expect(call).toContain('blocked')
  expect(call).toContain('Approval required')
  expect(call.slice(call.indexOf('--'))).toEqual([
    '--',
    'harn',
    'tui',
    '--conversation',
    '18f4a2',
    '--url',
    'http://127.0.0.1:5000',
  ])
})

test('old Herdr versions fall back to lifecycle reports', async () => {
  const calls: string[][] = []
  const reporter = new HerdrReporter(ENV, async (argv) => {
    calls.push([...argv])
    return calls.length > 1
  })

  await reporter.report({
    state: 'idle',
    conversationId: '18f4a2',
    url: 'http://127.0.0.1:4097',
  })
  await reporter.report({
    state: 'working',
    conversationId: '18f4a2',
    url: 'http://127.0.0.1:4097',
  })

  expect(calls).toHaveLength(3)
  expect(calls[0]).toContain('--')
  expect(calls[1]).not.toContain('--')
  expect(calls[2]).not.toContain('--')
})

test('reports coalesce to the latest pending state', async () => {
  const calls: string[][] = []
  let finishFirst = () => {}
  const first = new Promise<boolean>((resolve) => {
    finishFirst = () => resolve(true)
  })
  const reporter = new HerdrReporter(ENV, async (argv) => {
    calls.push([...argv])
    return calls.length === 1 ? first : true
  })

  const idle = reporter.report({ state: 'idle', url: 'http://127.0.0.1:4097' })
  const working = reporter.report({ state: 'working', url: 'http://127.0.0.1:4097' })
  const blocked = reporter.report({ state: 'blocked', url: 'http://127.0.0.1:4097' })
  finishFirst()
  await Promise.all([idle, working, blocked])

  expect(calls).toHaveLength(2)
  expect(calls[0]).toContain('idle')
  expect(calls[1]).toContain('blocked')
})

test('release is sent once', async () => {
  const calls: string[][] = []
  const reporter = new HerdrReporter(ENV, async (argv) => {
    calls.push([...argv])
    return true
  })

  await reporter.release()
  await reporter.release()

  expect(calls).toHaveLength(1)
  expect(calls[0]).toContain('release-agent')
})
