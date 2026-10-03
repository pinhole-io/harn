import { expect, test } from 'bun:test'

import { imageDisplayText } from './display'
import { imageAttachment } from './inspect'

const ONE_PIXEL_PNG = Uint8Array.from(
  Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
    'base64',
  ),
)

test('adds image markers without exposing image bytes', () => {
  const image = imageAttachment(ONE_PIXEL_PNG, 'screen shot')
  if (!image) throw new Error('test image was rejected')
  expect(imageDisplayText('describe this', [image])).toBe('describe this\n[image: screen shot.png]')
})
