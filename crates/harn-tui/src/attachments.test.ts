import { expect, test } from 'bun:test'

import { imageAttachment, imageDisplayText, inspectImage } from './attachments'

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

test('adds image markers without exposing image bytes', () => {
  const image = imageAttachment(ONE_PIXEL_PNG, 'screen shot')
  if (!image) throw new Error('test image was rejected')
  expect(imageDisplayText('describe this', [image])).toBe('describe this\n[image: screen shot.png]')
})
