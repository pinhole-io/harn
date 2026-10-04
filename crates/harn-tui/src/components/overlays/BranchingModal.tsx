import { useTerminalDimensions } from '@opentui/react'

import { theme } from '../../rendering/theme'
import { calculateModalLayout, ModalShell } from './ModalShell'

/** Modal shown while the server selects the new branch point. */
export function BranchingModal({ summarize }: { summarize: boolean }) {
  const dimensions = useTerminalDimensions()
  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 58,
    preferredHeight: 6,
    minimumWidth: 32,
    minimumHeight: 6,
  })

  return (
    <ModalShell layout={layout}>
      <box
        style={{
          alignItems: 'center',
          backgroundColor: theme.surface,
          flexDirection: 'column',
          flexGrow: 1,
          justifyContent: 'center',
          minHeight: 0,
          overflow: 'hidden',
          width: '100%',
        }}
      >
        <text bg={theme.surface} fg={theme.accent} wrapMode="none" truncate>
          Branching…
        </text>
        <text bg={theme.surface} fg={theme.textMuted} wrapMode="none" truncate>
          {summarize ? 'Summarizing the previous path' : 'Returning to the selected message'}
        </text>
      </box>
    </ModalShell>
  )
}
