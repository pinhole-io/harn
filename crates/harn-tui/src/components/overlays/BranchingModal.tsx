import { useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'
import { ModalFrame } from './ModalFrame'

/** Modal shown while the server selects the new branch point. */
export function BranchingModal({ summarize }: { summarize: boolean }) {
  const dimensions = useTerminalDimensions()
  const width = Math.max(32, Math.min(58, dimensions.width - 2))
  const height = 6

  return (
    <ModalFrame
      dimensions={dimensions}
      width={width}
      height={height}
      panelStyle={{
        alignItems: 'center',
        border: true,
        borderColor: theme.border,
        justifyContent: 'center',
      }}
    >
      <text fg={theme.accent}>Branching...</text>
      <text fg={theme.textMuted}>
        {summarize ? 'Summarizing the previous path' : 'Returning to the selected message'}
      </text>
    </ModalFrame>
  )
}
