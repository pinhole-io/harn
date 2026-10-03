import { imageInfo } from '@opentui/core'

import { MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS } from './limits'
import type { ImageAttachment } from './types'

const FORMAT_DETAILS = {
  gif: { mediaType: 'image/gif', extension: 'gif' },
  jpeg: { mediaType: 'image/jpeg', extension: 'jpg' },
  png: { mediaType: 'image/png', extension: 'png' },
  webp: { mediaType: 'image/webp', extension: 'webp' },
} as const

export function inspectImage(data: Uint8Array): {
  mediaType: string
  extension: string
} | null {
  if (data.byteLength === 0 || data.byteLength > MAX_IMAGE_BYTES) return null
  try {
    const info = imageInfo(data)
    const details = FORMAT_DETAILS[info.format as keyof typeof FORMAT_DETAILS]
    if (!details || info.width * info.height > MAX_IMAGE_PIXELS) return null
    return details
  } catch {
    return null
  }
}

export function imageAttachment(data: Uint8Array, filename: string): ImageAttachment | null {
  const details = inspectImage(data)
  if (!details) return null
  return {
    data: data.slice(),
    mediaType: details.mediaType,
    filename: safeFilename(filename, details.extension),
  }
}

function safeFilename(filename: string, extension: string): string {
  const cleaned = filename
    .replace(/[\u0000-\u001f\u007f/\\]/g, '-')
    .trim()
    .slice(0, 96)
  if (!cleaned) return `pasted-image.${extension}`
  return /\.[a-z0-9]{2,5}$/i.test(cleaned) ? cleaned : `${cleaned}.${extension}`
}
