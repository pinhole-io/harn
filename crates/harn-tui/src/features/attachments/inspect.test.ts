import { expect, test } from 'bun:test'

import { imageAttachment, inspectImage } from './inspect'

const ONE_PIXEL_PNG = Uint8Array.from(
  Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
    'base64',
  ),
)

test('accepts a pasted PNG and assigns a safe filename', () => {
  expect(inspectImage(ONE_PIXEL_PNG)).toEqual({
    mediaType: 'image/png',
    extension: 'png',
  })
  expect(imageAttachment(ONE_PIXEL_PNG, 'screen shot')).toMatchObject({
    mediaType: 'image/png',
    filename: 'screen shot.png',
  })
})

test('rejects malformed image bytes', () => {
  expect(inspectImage(new Uint8Array([1, 2, 3]))).toBeNull()
})
