import { useTerminalDimensions } from '@opentui/react'
import { useEffect, useState } from 'react'
import { slashPanelHeight, slashPanelWidth, slideHeight } from '../../features/commands/layout'
import { paletteRows } from '../../features/models/models'
import { sanitizeTerminalText } from '../../rendering/terminalText'
import { theme } from '../../rendering/theme'
import { centeredListWindow, wrapPickerIndex } from '../overlays/pickerNavigation'

const FRAME_MS = 16

export function SlashPanel({
  title,
  composerRows,
  items,
  selected,
}: {
  title: string
  composerRows: number
  items: readonly { id: string; group: string; label?: string; description?: string }[]
  selected: number
}) {
  const dimensions = useTerminalDimensions()
  const target = slashPanelHeight(dimensions.height, composerRows)
  const frame = slashPanelWidth(dimensions.width)
  const height = useSlide(target)
  const rows = paletteRows(
    items.map((item) => ({
      id: item.id,
      category: item.group,
      label: item.label ?? `/${item.id}`,
      description: item.description,
    })),
  ).filter((row) => row.kind !== 'header' || row.category !== title)
  const active = wrapPickerIndex(selected, items.length)
  const listHeight = Math.max(0, height - 2)
  const activeRow = rows.findIndex((row) => row.kind === 'item' && row.index === active)
  const rowWindow = centeredListWindow(activeRow >= 0 ? activeRow : 0, rows.length, listHeight)
  const shown = rows.slice(rowWindow.start, rowWindow.end)
  if (height <= 0) return null

  return (
    <box
      border={['top', 'left', 'right']}
      borderColor={theme.border}
      style={{
        backgroundColor: theme.canvas,
        bottom: composerRows,
        flexDirection: 'column',
        height,
        left: frame.left,
        overflow: 'hidden',
        position: 'absolute',
        width: frame.width,
        zIndex: 1,
      }}
    >
      <box
        style={{
          flexDirection: 'row',
          flexShrink: 0,
          height: 1,
          justifyContent: 'space-between',
          paddingLeft: 2,
          paddingRight: 2,
          width: '100%',
        }}
      >
        <text fg={theme.paletteSelection}>{sanitizeTerminalText(title)}</text>
        <text fg={theme.textFaint}>esc</text>
      </box>
      <box style={{ flexDirection: 'column', height: listHeight, width: '100%' }}>
        {shown.length === 0 ? (
          <box style={{ height: 1, paddingLeft: 2, paddingRight: 2, width: '100%' }}>
            <text fg={theme.textFaint}>No matches</text>
          </box>
        ) : (
          shown.map((row, rowIndex) => {
            if (row.kind === 'header') {
              return (
                <box
                  key={`h-${row.category}`}
                  style={{ height: 1, paddingLeft: 2, paddingRight: 2, width: '100%' }}
                >
                  <text fg={theme.paletteCategory}>{row.category}</text>
                </box>
              )
            }
            if (row.kind === 'gap') {
              return <box key={`gap-${rowIndex}`} style={{ height: 1, width: '100%' }} />
            }
            const marked = row.index === active
            return (
              <box
                key={row.item.id}
                style={{
                  backgroundColor: marked ? theme.paletteSelection : theme.canvas,
                  flexDirection: 'row',
                  height: 1,
                  paddingLeft: 2,
                  paddingRight: 2,
                  width: '100%',
                }}
              >
                <text fg={marked ? theme.paletteSelectionText : theme.text}>
                  {sanitizeTerminalText(row.item.label)}
                  {row.item.description ? `  ${sanitizeTerminalText(row.item.description)}` : ''}
                </text>
              </box>
            )
          })
        )}
      </box>
    </box>
  )
}

function useSlide(target: number): number {
  const [height, setHeight] = useState(0)
  useEffect(() => {
    if (height === target) return
    const timer = setInterval(() => {
      setHeight((current) => slideHeight(current, target))
    }, FRAME_MS)
    return () => {
      clearInterval(timer)
    }
  }, [height, target])
  return height
}
