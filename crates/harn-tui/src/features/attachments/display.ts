import type { ImageAttachment } from './types'

export function imageLabel(image: Pick<ImageAttachment, 'filename'>): string {
  return `[image: ${image.filename}]`
}

export function imageDisplayText(text: string, images: readonly ImageAttachment[] = []): string {
  const labels = images.map(imageLabel)
  return labels.length === 0 ? text : [text, ...labels].filter(Boolean).join('\n')
}
