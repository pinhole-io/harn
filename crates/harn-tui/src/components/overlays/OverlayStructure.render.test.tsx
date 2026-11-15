import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'
import { testRender } from '@opentui/react/test-utils'
import { act, type ReactNode } from 'react'

import { ConfigViewSchema } from '../../gen/harn_pb'
import { BranchingModal } from './BranchingModal'
import { BranchSummaryPicker } from './BranchSummaryPicker'
import { ClearConversationsPrompt } from './ClearConversationsPrompt'
import { ModelPicker } from './ModelPicker'
import { PluginSettings } from './PluginSettings'
import { QuestionPrompt } from './QuestionPrompt'

async function capture(node: ReactNode, width = 60, height = 18): Promise<string> {
  const view = await testRender(node, { width, height })
  try {
    await view.flush()
    return view.captureCharFrame()
  } finally {
    act(() => view.renderer.destroy())
  }
}

test('model and plugin overlays use the shared header and body structure', async () => {
  const model = await capture(
    <ModelPicker
      current="openai:test"
      enabled={null}
      thinking="none"
      reasoningLevels={['none', 'low', 'medium', 'high']}
      models={[]}
      page="commands"
      canBack={false}
      onBack={() => undefined}
      onClose={() => undefined}
      onOpenEnabled={() => undefined}
      onOpenModels={() => undefined}
      onOpenPluginSettings={() => undefined}
      onOpenToolApprovals={() => undefined}
      onOpenReasoning={() => undefined}
      onOpenConversations={() => undefined}
      onSelect={() => undefined}
      onSelectReasoning={() => undefined}
      onToggleEnabled={() => undefined}
    />,
  )
  const plugins = await capture(
    <PluginSettings
      view={create(ConfigViewSchema)}
      models={[]}
      schedules={[]}
      onClose={() => undefined}
      onSave={async () => undefined}
      onSaveCore={async () => undefined}
      onTogglePlugin={async () => undefined}
      onScheduleAction={async () => undefined}
    />,
  )

  expect(model).toContain('Commands')
  expect(model).toContain('Search')
  expect(plugins).toContain('Settings')
  expect(plugins).toContain('core')
  expect(plugins).toContain('server')
  expect(plugins).toContain('Server settings for approvals')
  expect(plugins).toContain('space toggles')
})

test('plugin list shows each plugin as enabled or disabled', async () => {
  const plugins = await capture(
    <PluginSettings
      view={create(ConfigViewSchema, {
        plugins: [
          {
            id: 'porque',
            enabled: true,
            description: 'Store and recall memory for the agent.',
          },
          { id: 'charlotte', enabled: false, description: 'Search the public web.' },
        ],
      })}
      models={[]}
      schedules={[]}
      onClose={() => undefined}
      onSave={async () => undefined}
      onSaveCore={async () => undefined}
      onTogglePlugin={async () => undefined}
      onScheduleAction={async () => undefined}
    />,
  )

  expect(plugins).toContain('porque')
  expect(plugins).toContain('charlotte')
  expect(plugins).toContain('enabled')
  expect(plugins).toContain('disabled')
})

test('tool approvals open on the core settings page', async () => {
  const core = await capture(
    <PluginSettings
      view={create(ConfigViewSchema, { core: { skipApprovals: true, shellHost: false } })}
      models={[]}
      schedules={[]}
      initialPage="core"
      onClose={() => undefined}
      onSave={async () => undefined}
      onSaveCore={async () => undefined}
      onTogglePlugin={async () => undefined}
      onScheduleAction={async () => undefined}
    />,
  )

  expect(core).toContain('Core settings')
  expect(core).toContain('Skip tool approvals')
  expect(core).toContain('Host shell')
  expect(core).toContain('on · file')
  expect(core).toContain('off')
})

test('host shell shows on when enabled', async () => {
  const core = await capture(
    <PluginSettings
      view={create(ConfigViewSchema, { core: { skipApprovals: false, shellHost: true } })}
      models={[]}
      schedules={[]}
      initialPage="core"
      onClose={() => undefined}
      onSave={async () => undefined}
      onSaveCore={async () => undefined}
      onTogglePlugin={async () => undefined}
      onScheduleAction={async () => undefined}
    />,
  )

  expect(core).toContain('Host shell')
  expect(core).toContain('on · file')
})

test('core settings lists the swarm coordination fields', async () => {
  const core = await capture(
    <PluginSettings
      view={create(ConfigViewSchema, {
        core: { coordination: 'orchestrate', maxParallelAgents: 4, taskRetries: 0 },
      })}
      models={[]}
      schedules={[]}
      initialPage="core"
      onClose={() => undefined}
      onSave={async () => undefined}
      onSaveCore={async () => undefined}
      onTogglePlugin={async () => undefined}
      onScheduleAction={async () => undefined}
    />,
    80,
    34,
  )

  expect(core).toContain('Coordination')
  expect(core).toContain('orchestrate')
  expect(core).toContain('Editor delegation')
  expect(core).toContain('Max tool rounds')
  expect(core).toContain('Tool loop rounds')
  expect(core).toContain('Max parallel agents')
  expect(core).toContain('4')
  expect(core).toContain('Task retries')
  expect(core).toContain('Task step cap')
  expect(core).toContain('Task token cap')
  expect(core).toContain('Task time cap (seconds)')
  expect(core).toContain('Run step cap')
  expect(core).toContain('Run token cap')
  expect(core).toContain('Run time cap (seconds)')
})

test('prompt and progress overlays fit their shared shells', async () => {
  const question = await capture(
    <QuestionPrompt
      question={{
        requestId: 'wide-question',
        prompt: `Confirm this action\n${'界'.repeat(12)}`,
        kind: 'boolean',
        defaultValue: true,
      }}
      onAnswer={() => undefined}
      onCancel={() => undefined}
    />,
    36,
    14,
  )
  const clear = await capture(
    <ClearConversationsPrompt
      clearing={false}
      onCancel={() => undefined}
      onConfirm={() => undefined}
    />,
    50,
    12,
  )
  const summary = await capture(
    <BranchSummaryPicker onClose={() => undefined} onSelect={() => undefined} />,
    40,
    10,
  )
  const branching = await capture(<BranchingModal summarize />, 50, 10)

  expect(question).toContain('Confirm this action')
  expect(question).toContain('Yes')
  expect(clear).toContain('Delete all visible conversations?')
  expect(summary).toContain('Summarize branch?')
  expect(branching).toContain('Branching…')
})
