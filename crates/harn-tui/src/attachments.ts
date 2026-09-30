import { imageInfo } from '@opentui/core'

export const MAX_IMAGE_COUNT = 4
export const MAX_IMAGE_BYTES = 900 * 1024
export const MAX_IMAGE_PIXELS = 16_000_000

const FORMAT_DETAILS = {
  gif: { mediaType: 'image/gif', extension: 'gif' },
  jpeg: { mediaType: 'image/jpeg', extension: 'jpg' },
  png: { mediaType: 'image/png', extension: 'png' },
  webp: { mediaType: 'image/webp', extension: 'webp' },
} as const

export type ImageAttachment = {
  data: Uint8Array
  mediaType: string
  filename: string
}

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

export function imageLabel(image: Pick<ImageAttachment, 'filename'>): string {
  return `[image: ${image.filename}]`
}

export function imageDisplayText(text: string, images: readonly ImageAttachment[] = []): string {
  const labels = images.map(imageLabel)
  return labels.length === 0 ? text : [text, ...labels].filter(Boolean).join('\n')
}

function safeFilename(filename: string, extension: string): string {
  const cleaned = filename
    .replace(/[\u0000-\u001f\u007f/\\]/g, '-')
    .trim()
    .slice(0, 96)
  if (!cleaned) return `pasted-image.${extension}`
  return /\.[a-z0-9]{2,5}$/i.test(cleaned) ? cleaned : `${cleaned}.${extension}`
}
