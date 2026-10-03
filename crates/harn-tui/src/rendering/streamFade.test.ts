import { describe, expect, test } from 'bun:test'

import {
  fadeColor,
  STREAM_FADE_MS,
  STREAM_FADE_STAGGER_MS,
  scheduleGlyphs,
  settlePieces,
} from './streamFade'
import { theme } from './theme'

describe('fadeColor', () => {
  test('a new glyph matches the background', () => {
    expect(fadeColor(0, theme.canvas, theme.text)).toBe(theme.canvas)
  })

  test('a settled glyph is the full color', () => {
    expect(fadeColor(STREAM_FADE_MS, theme.canvas, theme.text)).toBe(theme.text)
  })
})

describe('scheduleGlyphs', () => {
  test('the last glyph is the newest', () => {
    const pieces = scheduleGlyphs(undefined, 'ab', 1_000)
    expect(pieces.map((piece) => piece.text)).toEqual(['a', 'b'])
    expect(pieces[1]?.bornAt).toBe(1_000)
    expect(pieces[0]?.bornAt).toBe(1_000 - STREAM_FADE_STAGGER_MS)
  })

  test('a later chunk continues the ramp', () => {
    const first = scheduleGlyphs(undefined, 'a', 1_000)
    const second = scheduleGlyphs(first[0]?.bornAt, 'b', 1_004)
    expect(second[0]?.bornAt).toBeGreaterThanOrEqual(first[0]?.bornAt ?? 0)
    expect(second[0]?.bornAt).toBeLessThanOrEqual(1_004)
  })
})

describe('settlePieces', () => {
  test('aged glyphs move into the head', () => {
    const pieces = [
      { key: 0, text: 'A', bornAt: 0 },
      { key: 1, text: 'b', bornAt: 1_000 },
    ]
    expect(settlePieces(pieces, STREAM_FADE_MS)).toEqual({
      settled: 'A',
      live: [{ key: 1, text: 'b', bornAt: 1_000 }],
    })
  })
})
