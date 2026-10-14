const DETAILS = /<details\b[^>]*>\s*<summary\b[^>]*>([\s\S]*?)<\/summary>\s*([\s\S]*?)<\/details>/gi

const SUPERSCRIPT = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'] as const

/** Turn HTML details and footnote syntax into markdown the widget can draw. */
export function prepareMarkdown(text: string): string {
  return mapOutsideFences(text, (prose) => footnotes(details(prose)))
}

function details(text: string): string {
  return text.replace(DETAILS, (_match, summary: string, body: string) => {
    const title = summary.trim()
    const rest = body.trim()
    const lines = ['>']
    if (title) lines.push(`> **${title}**`)
    if (rest) {
      if (title) lines.push('>')
      for (const line of rest.split('\n')) lines.push(`> ${line}`.trimEnd())
    }
    return lines.join('\n')
  })
}

function footnotes(text: string): string {
  const defined = text.replace(
    /^\[\^([^\]]+)\]:[ \t]?([^\n]*)$/gm,
    (_match, id: string, body: string) => {
      const note = body.trim()
      return note ? `${mark(id)} ${note}` : mark(id)
    },
  )
  return defined.replace(/\[\^([^\]]+)\]/g, (_match, id: string) => mark(id))
}

function mark(id: string): string {
  if (!/^\d+$/.test(id)) return `(${id})`
  return Array.from(id, (digit) => SUPERSCRIPT[Number(digit)] ?? digit).join('')
}

const FENCE_LINE = /^ {0,3}(`{3,}|~{3,})(.*)$/

function readFence(line: string): { char: string; len: number; info: string } | undefined {
  const match = FENCE_LINE.exec(line)
  const marker = match?.[1]
  if (!marker) return undefined
  return { char: marker[0] ?? '`', len: marker.length, info: (match?.[2] ?? '').trim() }
}

function closesFence(
  open: { char: string; len: number },
  line: { char: string; len: number; info: string },
): boolean {
  return line.info.length === 0 && line.char === open.char && line.len >= open.len
}

export type OpenFenceTail = {
  settled: string
  lang: string
  body: string
}

type FenceMark = { char: string; len: number; index: number; lang: string }

/** The fence at the end of a stream. A closed fence stays live until prose follows it. */
export function openFenceTail(text: string): OpenFenceTail | undefined {
  const lines = text.split('\n')
  let open: FenceMark | undefined
  let closed: (FenceMark & { end: number }) | undefined
  for (let index = 0; index < lines.length; index += 1) {
    const match = FENCE_LINE.exec(lines[index] ?? '')
    const marker = match?.[1]
    if (!marker) continue
    const char = marker[0] ?? '`'
    const len = marker.length
    const info = (match?.[2] ?? '').trim()
    if (open && info.length === 0 && char === open.char && len >= open.len) {
      closed = { ...open, end: index }
      open = undefined
      continue
    }
    if (!open) {
      open = { char, len, index, lang: info }
      closed = undefined
    }
  }
  if (open) {
    return {
      settled: lines.slice(0, open.index).join('\n'),
      lang: open.lang,
      body: lines.slice(open.index + 1).join('\n'),
    }
  }
  if (!closed) return undefined
  const rest = lines.slice(closed.end + 1)
  if (rest.some((line) => line.trim().length > 0)) return undefined
  const inner = lines.slice(closed.index + 1, closed.end)
  return {
    settled: lines.slice(0, closed.index).join('\n'),
    lang: closed.lang,
    body: inner.length === 0 ? '' : `${inner.join('\n')}\n`,
  }
}

export type StreamTail =
  | { kind: 'prose'; text: string }
  | { kind: 'code'; lang: string; body: string }

export type StreamSplit = {
  settled: string
  tail?: StreamTail
}

/** Finished blocks stay in `settled`. The unfinished tail stays out of the markdown preview. */
export function splitStream(text: string): StreamSplit {
  const fence = openFenceTail(text)
  if (fence) {
    return { settled: fence.settled, tail: { kind: 'code', lang: fence.lang, body: fence.body } }
  }
  const lines = text.split('\n')
  let fenceMark: { char: string; len: number } | undefined
  let breakAt = -1
  for (let index = 0; index < lines.length; index += 1) {
    const line = readFence(lines[index] ?? '')
    if (line) {
      if (fenceMark && closesFence(fenceMark, line)) {
        fenceMark = undefined
        continue
      }
      if (!fenceMark) {
        fenceMark = line
        continue
      }
    }
    if (!fenceMark && (lines[index] ?? '').trim().length === 0) breakAt = index
  }
  if (breakAt < 0) return { settled: '', tail: { kind: 'prose', text } }
  const tail = lines.slice(breakAt + 1).join('\n')
  let settledEnd = breakAt
  while (settledEnd > 0 && (lines[settledEnd - 1] ?? '').trim().length === 0) settledEnd -= 1
  const settled = lines.slice(0, settledEnd).join('\n')
  if (tail.length === 0) return { settled }
  return { settled, tail: { kind: 'prose', text: tail } }
}

function mapOutsideFences(text: string, edit: (prose: string) => string): string {
  const lines = text.split('\n')
  const out: string[] = []
  const prose: string[] = []
  let fence: { char: string; len: number } | null = null

  const flush = () => {
    if (prose.length === 0) return
    out.push(...edit(prose.join('\n')).split('\n'))
    prose.length = 0
  }

  for (const line of lines) {
    const marker = readFence(line)
    if (marker) {
      const closes: boolean = fence !== null && closesFence(fence, marker)
      if (!fence || closes) {
        if (!fence) flush()
        out.push(line)
        fence = closes ? null : { char: marker.char, len: marker.len }
        continue
      }
    }
    if (fence) out.push(line)
    else prose.push(line)
  }
  flush()
  return out.join('\n')
}
