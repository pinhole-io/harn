import { expect, test } from 'bun:test'

import { FRAME_MS, TARGET_FPS } from './frameRate'
import { STREAM_FADE_TICK_MS } from './streamFade'

test('the fade tick uses the frame budget', () => {
  expect(TARGET_FPS).toBe(120)
  expect(FRAME_MS).toBe(8)
  expect(STREAM_FADE_TICK_MS).toBe(FRAME_MS)
})
