export const MAX_FRAME_LEN = 1024 * 1024

const LEN_PREFIX = 4

/**
 * Reads length-prefixed frames.
 * A frame is 4 little-endian bytes plus the payload.
 * `push` keeps a cursor so each input byte is copied a constant number of times.
 */
export class FrameDecoder {
  private raw = new Uint8Array(0)
  private start = 0
  private end = 0

  push(chunk: Uint8Array): Uint8Array<ArrayBufferLike>[] {
    this.append(chunk)
    const frames: Uint8Array[] = []
    while (this.end - this.start >= LEN_PREFIX) {
      const len = readU32LE(this.raw, this.start)
      if (len > MAX_FRAME_LEN) {
        this.raw = new Uint8Array(0)
        this.start = 0
        this.end = 0
        throw new Error('frame too large')
      }
      const frameLen = LEN_PREFIX + len
      if (this.end - this.start < frameLen) break
      const payloadStart = this.start + LEN_PREFIX
      frames.push(this.raw.slice(payloadStart, payloadStart + len))
      this.start += frameLen
    }
    return frames
  }

  /** Reject a stream that ended inside a frame. */
  finish(): void {
    if (this.end !== this.start) throw new Error('truncated frame')
  }

  private append(chunk: Uint8Array): void {
    if (chunk.byteLength === 0) return
    const pending = this.end - this.start
    const need = pending + chunk.byteLength
    if (this.start !== 0 || need > this.raw.length) {
      const next = new Uint8Array(need)
      if (pending > 0) next.set(this.raw.subarray(this.start, this.end), 0)
      this.raw = next
      this.start = 0
      this.end = pending
    }
    this.raw.set(chunk, this.end)
    this.end += chunk.byteLength
  }
}

export function encodeFrame(payload: Uint8Array): Uint8Array {
  if (payload.byteLength > MAX_FRAME_LEN) throw new Error('frame too large')
  const frame = new Uint8Array(LEN_PREFIX + payload.byteLength)
  new DataView(frame.buffer).setUint32(0, payload.byteLength, true)
  frame.set(payload, LEN_PREFIX)
  return frame
}

function readU32LE(buf: Uint8Array, offset: number): number {
  return new DataView(buf.buffer, buf.byteOffset + offset, LEN_PREFIX).getUint32(0, true)
}
