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
      models={[]}
      page="commands"
      canBack={false}
      onBack={() => undefined}
      onClose={() => undefined}
      onOpenEnabled={() => undefined}
      onOpenModels={() => undefined}
      onOpenPluginSettings={() => undefined}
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
      onScheduleAction={async () => undefined}
    />,
  )

  expect(model).toContain('Commands')
  expect(model).toContain('Search')
  expect(plugins).toContain('Plugin settings')
  expect(plugins).toContain('No plugin settings')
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
