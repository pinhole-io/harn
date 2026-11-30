import { expect, test } from 'bun:test'
import { testRender } from '@opentui/react/test-utils'
import { act } from 'react'

import { Transcript } from './Transcript'

test('a child tool shows its owner and a main tool does not', async () => {
  const view = await testRender(
    <Transcript
      lines={[
        {
          role: 'tool',
          text: 'settings.json',
          toolName: 'read',
          toolState: 'ok',
          toolOwner: 'Explorer',
        },
        { role: 'tool', text: 'ls', toolName: 'shell', toolState: 'ok' },
      ]}
      thinking={false}
      streaming={false}
    />,
    { width: 80, height: 12 },
  )

  try {
    await view.flush()
    const rows = view.captureCharFrame().split('\n')
    expect(rows.some((row) => row.includes('Explorer · read'))).toBe(true)
    const shell = rows.find((row) => row.includes('shell'))
    expect(shell === undefined).toBe(false)
    expect(shell?.includes('Explorer')).toBe(false)
    expect(/·\s+\S+\s+·\s+shell/.test(shell ?? '')).toBe(false)
  } finally {
    act(() => view.renderer.destroy())
  }
})
