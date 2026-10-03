import { SyntaxStyle } from '@opentui/core'

import { theme } from './theme'

const reply = SyntaxStyle.fromStyles(styles(theme.text, theme.accent))
const reasoning = SyntaxStyle.fromStyles(styles(theme.reasoning, theme.textMuted))

export function replyStyle(): SyntaxStyle {
  return reply
}

export function reasoningStyle(): SyntaxStyle {
  return reasoning
}

function styles(body: string, accent: string) {
  return {
    default: { fg: body },
    conceal: { fg: theme.textFaint },
    'markup.heading': { fg: accent, bold: true },
    'markup.heading.1': { fg: accent, bold: true },
    'markup.heading.2': { fg: accent, bold: true },
    'markup.heading.3': { fg: accent, bold: true },
    'markup.quote': { fg: theme.textFaint, italic: true },
    'markup.list': { fg: accent },
    'markup.raw': { fg: accent },
    'markup.raw.block': { fg: body },
    'markup.strong': { fg: body, bold: true },
    'markup.italic': { fg: body, italic: true },
    'markup.link': { fg: accent, underline: true },
    'markup.link.url': { fg: theme.textFaint },
    keyword: { fg: theme.paletteCategory, bold: true },
    type: { fg: accent },
    'type.builtin': { fg: accent, italic: true },
    constructor: { fg: accent },
    function: { fg: theme.agent },
    'function.builtin': { fg: theme.agent },
    'function.method': { fg: theme.agent },
    'function.macro': { fg: theme.paletteSelection },
    string: { fg: theme.paletteSelection },
    escape: { fg: theme.paletteSelection },
    comment: { fg: theme.textFaint, italic: true },
    'comment.documentation': { fg: theme.textFaint, italic: true },
    constant: { fg: theme.paletteSelection },
    'constant.builtin': { fg: theme.paletteSelection, italic: true },
    number: { fg: theme.paletteSelection },
    attribute: { fg: theme.textMuted },
    operator: { fg: theme.textMuted },
    property: { fg: body },
    variable: { fg: body },
    'variable.parameter': { fg: body },
    'variable.builtin': { fg: theme.error, italic: true },
  }
}
