import { SlashPanel } from '../components/panels/SlashPanel'
import { Transcript } from '../components/transcript/Transcript'
import type { Session } from '../features/chat'
import type { SlashItem } from '../features/commands'
import type { MentionRow } from '../features/mentions'
import { EMPTY_PROMPT } from '../rendering/labels'
import { theme } from '../rendering/theme'

type SlashView = {
  open: boolean
  composerRows: number
  items: SlashItem[]
  selected: number
}

type MentionView = {
  open: boolean
  items: MentionRow[]
  selected: number
}

export function ConversationView({
  session,
  slash,
  mention,
}: {
  session: Session
  slash: SlashView
  mention: MentionView
}) {
  const last = session.lines.at(-1)
  const empty = session.lines.length === 0
  const placeholder = session.busy && last?.role === 'user'
  const streaming = session.busy && (session.sawDelta || last?.role === 'reasoning')

  return (
    <>
      {empty ? (
        <box
          style={{
            alignItems: 'center',
            flexGrow: 1,
            justifyContent: 'center',
            width: '100%',
          }}
        >
          <text fg={theme.text}>
            <b>{EMPTY_PROMPT}</b>
          </text>
        </box>
      ) : (
        <Transcript lines={session.lines} thinking={placeholder} streaming={streaming} />
      )}
      {slash.open ? (
        <SlashPanel
          title="Commands"
          composerRows={slash.composerRows}
          items={slash.items}
          selected={slash.selected}
        />
      ) : mention.open ? (
        <SlashPanel
          title="Files"
          composerRows={slash.composerRows}
          items={mention.items}
          selected={mention.selected}
        />
      ) : null}
    </>
  )
}
