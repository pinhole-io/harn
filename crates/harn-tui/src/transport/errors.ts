export class ClientError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'ClientError'
  }
}

export function isAbort(err: unknown): boolean {
  return err instanceof Error && err.name === 'AbortError'
}

export function connectionError(err: unknown): ClientError {
  if (isAbort(err)) throw err
  return new ClientError('server unavailable')
}

export function statusMessage(status: number, bytes: Uint8Array): string {
  const text = new TextDecoder()
    .decode(bytes)
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .trim()
    .slice(0, 160)
  return text ? `http ${status}: ${text}` : `http ${status}`
}
