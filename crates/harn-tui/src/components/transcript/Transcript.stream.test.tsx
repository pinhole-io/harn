import { expect, test } from 'bun:test'
import { BoxRenderable, MarkdownRenderable, type Renderable, TextRenderable } from '@opentui/core'
import { testRender } from '@opentui/react/test-utils'
import { act, useState } from 'react'

import { Transcript } from './Transcript'

const FIRST = '```rs\nlet a = 1'
const SECOND = '```rs\nlet a = 1\nlet b = 2'
const CLOSED = '```rs\nlet a = 1\nlet b = 2\n```'

function Host({
  sink,
  text: initial = FIRST,
}: {
  sink: { setText: (text: string) => void }
  text?: string
}) {
  const [text, setText] = useState(initial)
  sink.setText = setText
  return <Transcript lines={[{ role: 'assistant', text }]} thinking={false} streaming />
}

function walk(node: Renderable): Renderable[] {
  return node.getChildren().flatMap((child) => [child, ...walk(child)])
}

function liveMarkdown(root: Renderable): MarkdownRenderable | undefined {
  return walk(root).find((node): node is MarkdownRenderable => node instanceof MarkdownRenderable)
}

test('a streaming reply does not preview markdown', async () => {
  const sink = { setText: (_text: string) => undefined }
  const view = await testRender(<Host sink={sink} text="The lamp is **bright" />, {
    width: 80,
    height: 16,
  })

  try {
    await view.flush()
    const before = proseText(view.renderer.root)
    expect(liveMarkdown(view.renderer.root) === undefined).toBe(true)
    expect(view.captureCharFrame()).toContain('**bright')

    act(() => {
      sink.setText('The lamp is **bright** now')
    })
    await view.flush()
    const frame = view.captureCharFrame()
    expect(liveMarkdown(view.renderer.root) === undefined).toBe(true)
    expect(proseText(view.renderer.root) === before).toBe(true)
    expect(frame).toContain('The lamp is **bright** now')
  } finally {
    act(() => view.renderer.destroy())
  }
})

function proseText(root: Renderable): TextRenderable {
  const text = walk(root).find(
    (node): node is TextRenderable =>
      node instanceof TextRenderable && node.plainText.includes('lamp'),
  )
  if (!text) throw new Error('streamed reply text is missing')
  return text
}

function codePanel(root: Renderable): BoxRenderable {
  const panel = walk(root).find(
    (node): node is BoxRenderable => node instanceof BoxRenderable && node.title === 'rs',
  )
  if (!panel) throw new Error('streamed code panel is missing')
  return panel
}

test('a streaming code panel keeps its place as text grows', async () => {
  const sink = { setText: (_text: string) => undefined }
  const view = await testRender(<Host sink={sink} />, { width: 80, height: 24 })

  try {
    await view.flush()
    const before = codePanel(view.renderer.root)
    const height = before.height
    expect(view.captureCharFrame()).toContain('let a = 1')

    act(() => {
      sink.setText(SECOND)
    })
    await view.flush()

    const after = codePanel(view.renderer.root)
    const frame = view.captureCharFrame()
    expect(after === before).toBe(true)
    expect(frame).toContain('let a = 1')
    expect(frame).toContain('let b = 2')
    expect(after.height).toBeGreaterThanOrEqual(height)
    expect(after.height - height).toBeLessThanOrEqual(2)

    act(() => {
      sink.setText(CLOSED)
    })
    await view.flush()
    expect(codePanel(view.renderer.root) === before).toBe(true)
    expect(view.captureCharFrame()).toContain('let b = 2')
  } finally {
    act(() => view.renderer.destroy())
  }
})
