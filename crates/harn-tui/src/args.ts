export const DEFAULT_URL = 'http://127.0.0.1:4097'

export function parseArgs(argv: string[]): { url: string } {
  let url = DEFAULT_URL
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index] ?? ''
    if (arg === '--url') {
      const value = argv[index + 1]
      if (!value) throw new Error('missing url')
      url = value
      index += 1
      continue
    }
    if (arg.startsWith('--url=')) {
      url = arg.slice('--url='.length)
      continue
    }
    throw new Error('unknown argument')
  }
  return { url: normalizeUrl(url) }
}

export function normalizeUrl(raw: string): string {
  let parsed: URL
  try {
    parsed = new URL(raw)
  } catch {
    throw new Error('invalid url')
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error('invalid url')
  }
  parsed.username = ''
  parsed.password = ''
  parsed.pathname = ''
  parsed.search = ''
  parsed.hash = ''
  return parsed.toString().replace(/\/$/, '')
}
