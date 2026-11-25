import { describe, expect, test } from 'bun:test'

import { encodeFrame, FrameDecoder, MAX_FRAME_LEN } from './frame'

describe('frames', () => {
  test('one frame round-trips', () => {
    const payload = new TextEncoder().encode('hi')
    const frames = new FrameDecoder().push(encodeFrame(payload))
    expect(frames).toHaveLength(1)
    expect(new TextDecoder().decode(frames[0])).toBe('hi')
  })

  test('a split frame assembles', () => {
    const frame = encodeFrame(new TextEncoder().encode('hello'))
    const decoder = new FrameDecoder()
    expect(decoder.push(frame.slice(0, 3))).toHaveLength(0)
    const frames = decoder.push(frame.slice(3))
    expect(new TextDecoder().decode(frames[0])).toBe('hello')
  })

  test('two frames in one chunk', () => {
    const first = encodeFrame(new TextEncoder().encode('a'))
    const second = encodeFrame(new TextEncoder().encode('b'))
    const chunk = new Uint8Array(first.byteLength + second.byteLength)
    chunk.set(first)
    chunk.set(second, first.byteLength)
    const frames = new FrameDecoder().push(chunk)
    expect(frames.map((frame) => new TextDecoder().decode(frame))).toEqual(['a', 'b'])
  })

  test('a clean end has no partial frame', () => {
    const decoder = new FrameDecoder()
    decoder.push(encodeFrame(new TextEncoder().encode('ok')))
    expect(() => decoder.finish()).not.toThrow()
  })

  test('a partial frame fails at end of stream', () => {
    const decoder = new FrameDecoder()
    decoder.push(encodeFrame(new TextEncoder().encode('ok')).slice(0, 2))
    expect(() => decoder.finish()).toThrow('truncated frame')
  })

  test('an oversized frame is rejected', () => {
    const prefix = new Uint8Array(4)
    new DataView(prefix.buffer).setUint32(0, MAX_FRAME_LEN + 1, true)
    expect(() => new FrameDecoder().push(prefix)).toThrow('frame too large')
  })
})
