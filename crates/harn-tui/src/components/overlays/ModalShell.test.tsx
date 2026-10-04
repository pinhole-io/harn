import { expect, test } from 'bun:test'
import { testRender } from '@opentui/react/test-utils'
import { act } from 'react'

import {
  calculateModalLayout,
  ModalBody,
  ModalFooter,
  ModalHeader,
  ModalShell,
  modalBodyRows,
  visibleItems,
} from './ModalShell'

test('modal geometry stays inside every terminal size', () => {
  const terminals = [
    { width: 1, height: 1 },
    { width: 20, height: 6 },
    { width: 80, height: 24 },
    { width: 200, height: 80 },
  ]

  for (const terminal of terminals) {
    const layout = calculateModalLayout(terminal, {
      preferredWidth: 96,
      preferredHeight: 24,
      minimumWidth: 42,
      minimumHeight: 10,
    })

    expect(layout.left).toBeGreaterThanOrEqual(0)
    expect(layout.top).toBeGreaterThanOrEqual(0)
    expect(layout.left + layout.width).toBeLessThanOrEqual(Math.max(1, terminal.width))
    expect(layout.top + layout.height).toBeLessThanOrEqual(Math.max(1, terminal.height))
    expect(layout.contentWidth).toBeGreaterThanOrEqual(0)
    expect(layout.contentHeight).toBeGreaterThanOrEqual(0)
    expect(modalBodyRows(layout, 4)).toBeGreaterThanOrEqual(0)
  }
})

test('item counts use complete rows only', () => {
  expect(visibleItems(7, 2)).toBe(3)
  expect(visibleItems(1, 2)).toBe(0)
  expect(visibleItems(0, 1)).toBe(0)
})

test('the shared shell keeps header, body, and footer on separate rows', async () => {
  const layout = calculateModalLayout(
    { width: 40, height: 12 },
    {
      preferredWidth: 32,
      preferredHeight: 8,
    },
  )
  const view = await testRender(
    <ModalShell layout={layout}>
      <ModalHeader title="Header" />
      <ModalBody>
        <text>Body</text>
      </ModalBody>
      <ModalFooter>Footer</ModalFooter>
    </ModalShell>,
    { width: 40, height: 12 },
  )

  try {
    await view.flush()
    const rows = view.captureCharFrame().split('\n')
    const header = rows.findIndex((row) => row.includes('Header'))
    const body = rows.findIndex((row) => row.includes('Body'))
    const footer = rows.findIndex((row) => row.includes('Footer'))

    expect(header).toBeGreaterThanOrEqual(0)
    expect(body).toBeGreaterThan(header)
    expect(footer).toBeGreaterThan(body)
  } finally {
    act(() => view.renderer.destroy())
  }
})

test('the shell clips children when the terminal cannot fit modal content', async () => {
  const layout = calculateModalLayout(
    { width: 5, height: 4 },
    {
      preferredWidth: 32,
      preferredHeight: 8,
      minimumWidth: 1,
      minimumHeight: 1,
    },
  )
  const view = await testRender(
    <ModalShell layout={layout}>
      <ModalHeader title="E" />
    </ModalShell>,
    { width: 5, height: 4 },
  )

  try {
    await view.flush()
    expect(view.captureCharFrame()).not.toContain('E')
  } finally {
    act(() => view.renderer.destroy())
  }
})
