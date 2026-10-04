import type { ReactNode } from 'react'

import { theme } from '../../rendering/theme'

export type TerminalDimensions = {
  width: number
  height: number
}

export type ModalLayout = {
  width: number
  height: number
  left: number
  top: number
  contentWidth: number
  contentHeight: number
}

type ModalLayoutOptions = {
  preferredWidth: number
  preferredHeight: number
  minimumWidth?: number
  minimumHeight?: number
}

const FRAME_COLUMNS = 4
const FRAME_ROWS = 4

export function calculateModalLayout(
  dimensions: TerminalDimensions,
  options: ModalLayoutOptions,
): ModalLayout {
  const terminalWidth = Math.max(1, Math.floor(dimensions.width))
  const terminalHeight = Math.max(1, Math.floor(dimensions.height))
  const maximumWidth = Math.max(1, terminalWidth - 2)
  const maximumHeight = Math.max(1, terminalHeight - 2)
  const minimumWidth = Math.min(maximumWidth, Math.max(1, options.minimumWidth ?? 1))
  const minimumHeight = Math.min(maximumHeight, Math.max(1, options.minimumHeight ?? 1))
  const width = Math.max(minimumWidth, Math.min(maximumWidth, options.preferredWidth))
  const height = Math.max(minimumHeight, Math.min(maximumHeight, options.preferredHeight))

  return {
    width,
    height,
    left: Math.max(0, Math.floor((terminalWidth - width) / 2)),
    top: Math.max(0, Math.floor((terminalHeight - height) / 2)),
    contentWidth: Math.max(0, width - FRAME_COLUMNS),
    contentHeight: Math.max(0, height - FRAME_ROWS),
  }
}

export function modalBodyRows(layout: ModalLayout, fixedRows: number): number {
  return Math.max(0, layout.contentHeight - Math.max(0, fixedRows))
}

export function visibleItems(bodyRows: number, itemHeight = 1): number {
  return Math.max(0, Math.floor(bodyRows / Math.max(1, itemHeight)))
}

export function ModalShell({ layout, children }: { layout: ModalLayout; children: ReactNode }) {
  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
        zIndex: 10,
      }}
    >
      <box
        style={{
          backgroundColor: theme.surface,
          border: true,
          borderColor: theme.border,
          flexDirection: 'column',
          height: layout.height,
          left: layout.left,
          maxHeight: layout.height,
          maxWidth: layout.width,
          minHeight: 0,
          minWidth: 0,
          overflow: 'hidden',
          padding: 1,
          position: 'absolute',
          top: layout.top,
          width: layout.width,
        }}
      >
        <box
          style={{
            flexDirection: 'column',
            height: layout.contentHeight,
            maxHeight: layout.contentHeight,
            maxWidth: layout.contentWidth,
            minHeight: 0,
            minWidth: 0,
            overflow: 'hidden',
            width: layout.contentWidth,
          }}
        >
          {layout.contentWidth > 0 && layout.contentHeight > 0 ? children : null}
        </box>
      </box>
    </box>
  )
}

export function ModalHeader({ title, hint = 'Esc' }: { title: string; hint?: string }) {
  return (
    <box
      style={{
        flexDirection: 'row',
        flexShrink: 0,
        height: 1,
        overflow: 'hidden',
        width: '100%',
      }}
    >
      <text
        bg={theme.surface}
        fg={theme.text}
        wrapMode="none"
        truncate
        style={{ flexGrow: 1, minWidth: 0 }}
      >
        {title}
      </text>
      {hint ? (
        <text bg={theme.surface} fg={theme.textFaint} wrapMode="none">
          {hint}
        </text>
      ) : null}
    </box>
  )
}

export function ModalBody({ children }: { children: ReactNode }) {
  return (
    <box
      style={{
        flexDirection: 'column',
        flexGrow: 1,
        minHeight: 0,
        overflow: 'hidden',
        width: '100%',
      }}
    >
      {children}
    </box>
  )
}

export function ModalFooter({ children, error = false }: { children: ReactNode; error?: boolean }) {
  return (
    <text
      bg={theme.surface}
      fg={error ? theme.error : theme.textMuted}
      wrapMode="none"
      truncate
      style={{ flexShrink: 0, height: 1, width: '100%' }}
    >
      {children}
    </text>
  )
}
