import { expect, test } from 'bun:test'

import { slashPanelHeight, slashPanelWidth, slideHeight } from './layout'

test('the panel stays inside the terminal', () => {
  expect(slashPanelHeight(40, 3)).toBe(8)
  expect(slashPanelHeight(25, 3)).toBe(7)
  expect(slashPanelHeight(10, 3)).toBe(7)
  expect(slashPanelHeight(0, 3)).toBe(0)
  expect(slashPanelWidth(100)).toEqual({ width: 100, left: 0 })
  expect(slashPanelWidth(20)).toEqual({ width: 20, left: 0 })
  expect(slashPanelWidth(0)).toEqual({ width: 0, left: 0 })
})

test('the slide reaches the target', () => {
  let height = 0
  for (let frame = 0; frame < 12; frame += 1) height = slideHeight(height, 32)
  expect(height).toBe(32)
  expect(slideHeight(32, 32)).toBe(32)
})
