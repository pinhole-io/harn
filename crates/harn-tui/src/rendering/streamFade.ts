import { useEffect, useState } from 'react'

import { FRAME_MS } from './frameRate'
import { theme } from './theme'

export const STREAM_FADE_MS = 480
export const STREAM_FADE_TICK_MS = FRAME_MS
export const STREAM_FADE_STAGGER_MS = 12

export type StreamFadeChunk = {
  key: number
  text: string
  fg: string
}

export type StreamFadeView = {
  active: boolean
  head: string
  chunks: StreamFadeChunk[]
}

type FadePiece = {
  key: number
  text: string
  bornAt: number
}

const HEX = /^#([\da-f]{3}|[\da-f]{6})$/i

function hexChannels(color: string): [number, number, number] | undefined {
  const match = HEX.exec(color)
  const raw = match?.[1]
  if (!raw) return undefined
  if (raw.length === 3) {
    return [0, 1, 2].map((index) => {
      const nibble = raw[index] ?? '0'
      return Number.parseInt(nibble + nibble, 16)
    }) as [number, number, number]
  }
  return [0, 2, 4].map((index) => Number.parseInt(raw.slice(index, index + 2), 16)) as [
    number,
    number,
    number,
  ]
}

function toHex(channel: number): string {
  return Math.max(0, Math.min(255, Math.round(channel)))
    .toString(16)
    .padStart(2, '0')
}

export function mixHex(from: string, to: string, t: number): string {
  const start = hexChannels(from)
  const end = hexChannels(to)
  if (!start || !end) return t >= 1 ? to : from
  const amount = Math.max(0, Math.min(1, t))
  return `#${start
    .map((value, index) => toHex(value + ((end[index] ?? value) - value) * amount))
    .join('')}`
}

function smoothstep(t: number): number {
  const amount = Math.max(0, Math.min(1, t))
  return amount * amount * (3 - 2 * amount)
}

export function fadeColor(ageMs: number, from: string, to: string): string {
  return mixHex(from, to, smoothstep(ageMs / STREAM_FADE_MS))
}

/** Place each new glyph on a ramp so the newest one is the faintest. */
export function scheduleGlyphs(
  previousBorn: number | undefined,
  text: string,
  now: number,
): Array<{ text: string; bornAt: number }> {
  const glyphs = Array.from(text)
  if (glyphs.length === 0) return []
  const step = STREAM_FADE_STAGGER_MS
  const earliest =
    previousBorn === undefined ? now - (glyphs.length - 1) * step : previousBorn + step
  if (earliest >= now) {
    return glyphs.map((glyph) => ({ text: glyph, bornAt: now }))
  }
  const naturalStart = now - (glyphs.length - 1) * step
  const start = Math.max(earliest, naturalStart)
  const end = start + (glyphs.length - 1) * step
  if (end <= now) {
    return glyphs.map((glyph, index) => ({ text: glyph, bornAt: start + index * step }))
  }
  const compressed = roomStep(now - earliest, glyphs.length)
  return glyphs.map((glyph, index) => ({
    text: glyph,
    bornAt: earliest + index * compressed,
  }))
}

function roomStep(room: number, count: number): number {
  if (count <= 1) return 0
  return Math.max(0, room) / (count - 1)
}

export function settlePieces(
  pieces: FadePiece[],
  now: number,
): { settled: string; live: FadePiece[] } {
  let index = 0
  while (index < pieces.length && now - pieces[index].bornAt >= STREAM_FADE_MS) index += 1
  return {
    settled: pieces
      .slice(0, index)
      .map((piece) => piece.text)
      .join(''),
    live: pieces.slice(index),
  }
}

function colorizePieces(pieces: FadePiece[], now: number, fg: string): StreamFadeChunk[] {
  return pieces.map((piece) => ({
    key: piece.key,
    text: piece.text,
    fg: fadeColor(Math.max(0, now - piece.bornAt), theme.canvas, fg),
  }))
}

type FadeState = {
  settled: string
  pieces: FadePiece[]
  previous: string
  nextKey: number
}

function boot(content: string, streaming: boolean): FadeState {
  if (!streaming || content.length === 0) {
    return { settled: content, pieces: [], previous: content, nextKey: 0 }
  }
  const scheduled = scheduleGlyphs(undefined, content, Date.now())
  return {
    settled: '',
    pieces: scheduled.map((piece, index) => ({ ...piece, key: index })),
    previous: content,
    nextKey: scheduled.length,
  }
}

function pushText(state: FadeState, content: string, now: number): void {
  if (content === state.previous) return
  if (!content.startsWith(state.previous)) {
    const scheduled = scheduleGlyphs(undefined, content, now)
    state.settled = ''
    state.pieces = scheduled.map((piece, index) => ({ ...piece, key: index }))
    state.previous = content
    state.nextKey = scheduled.length
  } else {
    const added = content.slice(state.previous.length)
    const previousBorn = state.pieces.at(-1)?.bornAt
    const scheduled = scheduleGlyphs(previousBorn, added, now)
    for (const piece of scheduled) {
      state.pieces.push({ ...piece, key: state.nextKey })
      state.nextKey += 1
    }
    state.previous = content
  }
  const settled = settlePieces(state.pieces, now)
  state.settled += settled.settled
  state.pieces = settled.live
}

function evolve(state: FadeState, content: string, now: number): FadeState {
  const next: FadeState = {
    settled: state.settled,
    pieces: state.pieces,
    previous: state.previous,
    nextKey: state.nextKey,
  }
  if (next.previous !== content) {
    next.pieces = [...next.pieces]
    pushText(next, content, Date.now())
    return next
  }
  const settled = settlePieces(next.pieces, now)
  if (!settled.settled) return next
  return { ...next, settled: next.settled + settled.settled, pieces: settled.live }
}

function sameFade(left: FadeState, right: FadeState): boolean {
  if (
    left.settled !== right.settled ||
    left.previous !== right.previous ||
    left.nextKey !== right.nextKey ||
    left.pieces.length !== right.pieces.length
  ) {
    return false
  }
  return left.pieces.every((piece, index) => piece.key === right.pieces[index]?.key)
}

/** Dim the newest glyphs. Brighten them as they settle. */
export function useStreamFade(content: string, streaming: boolean, fg: string): StreamFadeView {
  const [now, setNow] = useState(() => Date.now())
  const [state, setState] = useState(() => boot(content, streaming))
  const viewState = evolve(state, content, now)
  if (!sameFade(state, viewState)) setState(viewState)

  const fading = viewState.pieces.some((piece) => now - piece.bornAt < STREAM_FADE_MS)
  useEffect(() => {
    if (!fading) return
    const timer = setInterval(() => {
      setNow(Date.now())
    }, STREAM_FADE_TICK_MS)
    return () => clearInterval(timer)
  }, [fading])

  if (!streaming && viewState.pieces.length === 0) {
    return { active: false, head: content, chunks: [] }
  }
  if (viewState.pieces.length === 0) return { active: false, head: viewState.settled, chunks: [] }
  return {
    active: true,
    head: viewState.settled,
    chunks: colorizePieces(viewState.pieces, now, fg),
  }
}
