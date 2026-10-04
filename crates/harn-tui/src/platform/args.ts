export const DEFAULT_URL = 'http://127.0.0.1:4097'

export interface Args {
  url: string
  conversation?: string
}

export function parseArgs(argv: string[]): Args {
  let url = DEFAULT_URL
  let conversation: string | undefined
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
    if (arg === '--conversation') {
      const value = argv[index + 1]
      if (!value) throw new Error('missing conversation')
      conversation = value
      index += 1
      continue
    }
    if (arg.startsWith('--conversation=')) {
      const value = arg.slice('--conversation='.length)
      if (!value) throw new Error('missing conversation')
      conversation = value
      continue
    }
    throw new Error('unknown argument')
  }
  return { url: normalizeUrl(url), conversation }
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
