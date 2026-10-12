import { expect, test } from 'bun:test'

import { openFenceTail, prepareMarkdown, splitStream } from './markdown'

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

test('an unfinished reply stays plain text', () => {
  expect(splitStream('The lamp is **bright')).toEqual({
    settled: '',
    tail: { kind: 'prose', text: 'The lamp is **bright' },
  })
  expect(splitStream('| a | b |\n| --- | --- |\n| 1 |')).toEqual({
    settled: '',
    tail: { kind: 'prose', text: '| a | b |\n| --- | --- |\n| 1 |' },
  })
})

test('a finished block stays settled and the next line stays plain', () => {
  expect(splitStream('Hello.\n\n| a |')).toEqual({
    settled: 'Hello.',
    tail: { kind: 'prose', text: '| a |' },
  })
  expect(splitStream('```\n\ninside\n```\n\nnext')).toEqual({
    settled: '```\n\ninside\n```',
    tail: { kind: 'prose', text: 'next' },
  })
  expect(splitStream('Hello.\n\n')).toEqual({ settled: 'Hello.' })
})

test('an open fence is the live tail', () => {
  expect(openFenceTail('See the lamp.\n```rs\nlet a = 1')).toEqual({
    settled: 'See the lamp.',
    lang: 'rs',
    body: 'let a = 1',
  })
})

test('a closed fence stays in the settled text once prose follows', () => {
  expect(openFenceTail('```rs\nlet a = 1\n```\nDone.')).toBeUndefined()
})

test('a trailing closed fence stays the live panel', () => {
  expect(openFenceTail('```rs\nlet a = 1\n')).toEqual({
    settled: '',
    lang: 'rs',
    body: 'let a = 1\n',
  })
  expect(openFenceTail('```rs\nlet a = 1\n```')).toEqual({
    settled: '',
    lang: 'rs',
    body: 'let a = 1\n',
  })
  expect(openFenceTail('See.\n```rs\nlet a = 1\n```\n')).toEqual({
    settled: 'See.',
    lang: 'rs',
    body: 'let a = 1\n',
  })
})

test('fence edges stay closed or open for the right marker', () => {
  expect(openFenceTail('')).toBeUndefined()
  expect(openFenceTail('```rs')).toEqual({ settled: '', lang: 'rs', body: '' })
  expect(openFenceTail('~~~~\nplain')).toEqual({ settled: '', lang: '', body: 'plain' })
  expect(openFenceTail('   ```ts\nconst n = 1')).toEqual({
    settled: '',
    lang: 'ts',
    body: 'const n = 1',
  })
  expect(openFenceTail('    ```ts\nconst n = 1')).toBeUndefined()
  expect(openFenceTail('````md\n```\nstill')).toEqual({
    settled: '',
    lang: 'md',
    body: '```\nstill',
  })
  expect(openFenceTail('```rs info\nlet a = 1\n```rs')).toEqual({
    settled: '',
    lang: 'rs info',
    body: 'let a = 1\n```rs',
  })
  expect(openFenceTail('```rs\nlet a = 1\n```\n\n```go\nfmt')).toEqual({
    settled: '```rs\nlet a = 1\n```\n',
    lang: 'go',
    body: 'fmt',
  })
})

test('a fenced example stays source text', () => {
  const source = ['```html', '<details>', '[^1]', '```', 'See [^2].'].join('\n')
  const out = prepareMarkdown(source)
  expect(out.includes('<details>')).toBe(true)
  expect(out.includes('[^1]')).toBe(true)
  expect(out.includes('See ².')).toBe(true)
})
