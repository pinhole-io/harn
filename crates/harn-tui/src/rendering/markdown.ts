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
    const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line)
    if (match?.[1]) {
      const marker = match[1]
      const char = marker[0] ?? '`'
      const len = marker.length
      const info = (match[2] ?? '').trim()
      let closes = false
      if (fence !== null && info.length === 0 && char === fence.char && len >= fence.len) {
        closes = true
      }
      if (!fence || closes) {
        if (!fence) flush()
        out.push(line)
        fence = closes ? null : { char, len }
        continue
      }
    }
    if (fence) out.push(line)
    else prose.push(line)
  }
  flush()
  return out.join('\n')
}
