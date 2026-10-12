const MIN_PANEL_HEIGHT = 7

export function slashPanelHeight(rows: number, composerRows: number): number {
  if (rows <= 0) return 0
  const target = Math.max(Math.floor(rows * 0.2), MIN_PANEL_HEIGHT)
  const room = Math.max(0, rows - Math.max(0, composerRows))
  return Math.min(target, room)
}

/** The panel covers the terminal width. */
export function slashPanelWidth(columns: number): { width: number; left: number } {
  if (columns <= 0) return { width: 0, left: 0 }
  return { width: columns, left: 0 }
}

/** One step of the open animation. A few frames reach the target. */
export function slideHeight(current: number, target: number): number {
  if (current === target) return target
  const delta = target - current
  const step = Math.max(1, Math.ceil(Math.abs(delta) * 0.35))
  const move = Math.min(Math.abs(delta), step)
  return current + (delta > 0 ? move : -move)
}
