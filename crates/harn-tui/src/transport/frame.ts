export const MAX_FRAME_LEN = 1024 * 1024

const LEN_PREFIX = 4

/** Reads length-prefixed frames. A frame is 4 little-endian bytes plus the payload. */
export class FrameDecoder {
  private buf: Uint8Array<ArrayBufferLike> = new Uint8Array(0)

  push(chunk: Uint8Array): Uint8Array<ArrayBufferLike>[] {
    this.buf = concat(this.buf, chunk)
    const frames: Uint8Array[] = []
    while (this.buf.length >= LEN_PREFIX) {
      const len = readU32LE(this.buf)
      if (len > MAX_FRAME_LEN) {
        this.buf = new Uint8Array(0)
        throw new Error('frame too large')
      }
      const frameLen = LEN_PREFIX + len
      if (this.buf.length < frameLen) break
      frames.push(this.buf.slice(LEN_PREFIX, frameLen))
      this.buf = this.buf.slice(frameLen)
    }
    return frames
  }
}

export function encodeFrame(payload: Uint8Array): Uint8Array {
  if (payload.byteLength > MAX_FRAME_LEN) throw new Error('frame too large')
  const frame = new Uint8Array(LEN_PREFIX + payload.byteLength)
  new DataView(frame.buffer).setUint32(0, payload.byteLength, true)
  frame.set(payload, LEN_PREFIX)
  return frame
}

function concat(left: Uint8Array, right: Uint8Array): Uint8Array {
  if (right.byteLength === 0) return left
  const next = new Uint8Array(left.byteLength + right.byteLength)
  next.set(left)
  next.set(right, left.byteLength)
  return next
}

function readU32LE(buf: Uint8Array): number {
  return new DataView(buf.buffer, buf.byteOffset, buf.byteLength).getUint32(0, true)
}
