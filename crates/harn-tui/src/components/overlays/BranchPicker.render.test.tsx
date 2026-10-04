import { expect, test } from 'bun:test'
import { testRender } from '@opentui/react/test-utils'
import { act } from 'react'

import { BranchPicker } from './BranchPicker'

test('branch choices stay below the heading and inside the modal', async () => {
  const choices = Array.from({ length: 12 }, (_, index) => ({
    id: `choice-${index}`,
    text: `Choice ${index}`,
    active: index === 0,
  }))
  const view = await testRender(
    <BranchPicker
      title="Branch"
      choices={choices}
      onClose={() => undefined}
      onSelect={() => undefined}
    />,
    { width: 80, height: 12 },
  )

  try {
    await view.flush()
    const frame = view.captureCharFrame()
    const rows = frame.split('\n')
    const heading = rows.findIndex((row) => row.includes('Branch'))
    const firstChoice = rows.findIndex((row) => row.includes('Choice 0'))

    expect(firstChoice).toBe(heading + 1)
    expect(frame).toContain('Choice 4')
    expect(frame).not.toContain('Choice 5')
  } finally {
    act(() => view.renderer.destroy())
  }
})
