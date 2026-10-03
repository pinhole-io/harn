import { useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'

/** Modal shown while the server selects the new branch point. */
export function BranchingModal({ summarize }: { summarize: boolean }) {
  const dimensions = useTerminalDimensions()
  const width = Math.max(32, Math.min(58, dimensions.width - 2))
  const height = 6
  const left = Math.max(0, Math.floor((dimensions.width - width) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - height) / 2))

  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
      }}
    >
      <box
        style={{
          alignItems: 'center',
          backgroundColor: theme.surface,
          border: true,
          borderColor: theme.border,
          flexDirection: 'column',
          height,
          justifyContent: 'center',
          left,
          position: 'absolute',
          top,
          width,
        }}
      >
        <text fg={theme.accent}>Branching...</text>
        <text fg={theme.textMuted}>
          {summarize ? 'Summarizing the previous path' : 'Returning to the selected message'}
        </text>
      </box>
    </box>
  )
}
