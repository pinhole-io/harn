import { expect, test } from 'bun:test'

import { prepareMarkdown } from './markdown'

test('a details block shows the summary and the body', () => {
  const source = [
    '<details>',
    '<summary>Click to reveal</summary>',
    'The lamp catches only when the words are said.',
    '</details>',
  ].join('\n')
  const out = prepareMarkdown(source)
  expect(out.includes('<details>')).toBe(false)
  expect(out.includes('<summary>')).toBe(false)
  expect(out.includes('**Click to reveal**')).toBe(true)
  expect(out.includes('The lamp catches only when the words are said.')).toBe(true)
})

test('a footnote is a mark, not a link', () => {
  const source = "Here's a claim.[^1]\n\n[^1]: And the source."
  expect(prepareMarkdown(source)).toBe("Here's a claim.¹\n\n¹ And the source.")
})

test('a fenced example stays source text', () => {
  const source = ['```html', '<details>', '[^1]', '```', 'See [^2].'].join('\n')
  const out = prepareMarkdown(source)
  expect(out.includes('<details>')).toBe(true)
  expect(out.includes('[^1]')).toBe(true)
  expect(out.includes('See ².')).toBe(true)
})
