import type { BoxProps } from '@opentui/react'
import type { ReactNode } from 'react'

import { theme } from '../../rendering/theme'

type BoxStyle = NonNullable<BoxProps['style']>

type ModalPanelStyle = Pick<
  BoxStyle,
  'alignItems' | 'border' | 'borderColor' | 'justifyContent' | 'padding'
>

export type ModalFrameProps = {
  children: ReactNode
  dimensions: {
    width: number
    height: number
  }
  width: number
  height: number
  left?: number
  top?: number
  zIndex?: BoxStyle['zIndex']
  panelStyle?: ModalPanelStyle
}

export function ModalFrame({
  children,
  dimensions,
  width,
  height,
  left = Math.max(0, Math.floor((dimensions.width - width) / 2)),
  top = Math.max(0, Math.floor((dimensions.height - height) / 2)),
  zIndex,
  panelStyle,
}: ModalFrameProps) {
  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
        ...(zIndex === undefined ? {} : { zIndex }),
      }}
    >
      <box
        style={{
          backgroundColor: theme.surface,
          flexDirection: 'column',
          height,
          left,
          position: 'absolute',
          top,
          width,
          ...panelStyle,
        }}
      >
        {children}
      </box>
    </box>
  )
}
