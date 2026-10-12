export type PickerMovement = -1 | 1

export type ListWindow = {
  start: number
  end: number
}

export function isKeyboardRelease(eventType: string): boolean {
  return eventType === 'release'
}

export function isEscapeKey(name: string): boolean {
  return name === 'escape' || name === 'esc'
}

export function pickerMovement(name: string): PickerMovement | null {
  if (name === 'up') return -1
  if (name === 'down') return 1
  return null
}

export function isEnterKey(name: string): boolean {
  return name === 'return' || name === 'enter' || name === 'linefeed'
}

export function wrapPickerIndex(index: number, length: number): number {
  if (length <= 0) return 0
  return ((index % length) + length) % length
}

export function movePickerIndex(index: number, length: number, movement: PickerMovement): number {
  return wrapPickerIndex(index + movement, length)
}

export function centeredListWindow(
  activeIndex: number,
  length: number,
  height: number,
): ListWindow {
  if (length <= 0 || height <= 0) return { start: 0, end: 0 }

  const size = Math.min(height, length)
  let start = Math.max(0, activeIndex - Math.floor(size / 2))
  if (start + size > length) start = length - size
  return { start, end: start + size }
}
