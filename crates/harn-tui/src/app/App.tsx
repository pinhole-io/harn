import { useEffect, useRef, useState } from 'react'

import { Composer } from '../components/composer/Composer'
import { subAgentLabel } from '../components/panels/SubAgents'
import type { ImageAttachment } from '../features/attachments'
import { failTurn, localNotice } from '../features/chat'
import { useSlash } from '../features/commands'
import { useMention } from '../features/mentions'
import { debugEnabled } from '../platform/log'
import { theme } from '../rendering/theme'
import { fetchInfo } from '../transport'
import { AppOverlays } from './AppOverlays'
import { ConversationView } from './ConversationView'
import { Fps } from './Fps'
import { useAppKeyboard } from './useAppKeyboard'
import type { BranchNavigationController } from './useBranchNavigation'
import { useBranchNavigation } from './useBranchNavigation'
import { useConversationRuntime } from './useConversationRuntime'
import type { ModelSelectionController } from './useModelSelection'
import { useModelSelection } from './useModelSelection'
import type { TurnRunnerController } from './useTurnRunner'
import { useTurnRunner } from './useTurnRunner'

export { isTurnCancelKey } from './useAppKeyboard'

export function App({ url, onQuit }: { url: string; onQuit: () => void }) {
  const [link, setLink] = useState<'connected' | 'offline'>('offline')
  const [workspace, setWorkspace] = useState('')
  const turnsRef = useRef<TurnRunnerController | null>(null)
  const modelsRef = useRef<ModelSelectionController | null>(null)
  const branchesRef = useRef<BranchNavigationController | null>(null)

  const conversations = useConversationRuntime({
    url,
    link,
    host: {
      turns: {
        isRunning: (id) => turnsRef.current?.isRunning(id) ?? false,
        runningIds: () => turnsRef.current?.runningIds() ?? new Set<string>(),
        onConversationSelected: (id) => turnsRef.current?.onConversationSelected(id),
        resumeTurn: (id, commandId) => turnsRef.current?.resumeTurn(id, commandId),
        resetQuestionTracking: () => turnsRef.current?.resetQuestionTracking(),
      },
      models: {
        onConversationSelected: (snapshot) => modelsRef.current?.onConversationSelected(snapshot),
      },
      branches: {
        resetForConversation: () => branchesRef.current?.resetForConversation(),
      },
    },
  })
  const models = useModelSelection({
    url,
    conversationIdRef: conversations.conversationIdRef,
    busy: conversations.session.busy,
    host: {
      isBusy: () => turnsRef.current?.busyRef.current ?? false,
      onError: (message) => conversations.setSession((current) => failTurn(current, message)),
    },
  })
  const turns = useTurnRunner({
    url,
    runtime: conversations,
    models,
    setLink,
    clearBranchDraft: () => branchesRef.current?.clearDraft(),
  })
  const branches = useBranchNavigation({
    url,
    busy: conversations.session.busy,
    runtime: conversations,
    isBusy: () => turnsRef.current?.busyRef.current ?? false,
  })
  turnsRef.current = turns
  modelsRef.current = models
  branchesRef.current = branches

  useEffect(() => {
    let alive = true
    const saved = models.captureBootstrapSelection()
    void fetchInfo(url)
      .then(async (server) => {
        if (!alive) return
        setLink('connected')
        models.setServerDefaults(server)
        conversations.setSessionsEnabled(server.sessionsEnabled)
        if (server.workspace.trim()) setWorkspace(server.workspace)
        if (server.sessionsEnabled) {
          try {
            await conversations.bootstrapSessions(() => alive)
          } catch {
            if (alive) {
              conversations.setSession((current) => failTurn(current, 'conversation not loaded'))
            }
          }
        } else {
          conversations.resetWithoutSessions()
        }
        if (!alive) return
        await models.restoreBootstrap(server, saved, () => alive)
      })
      .catch(() => {
        if (alive) setLink('offline')
      })
    return () => {
      alive = false
    }
  }, [url])

  const slash = useSlash({
    busy: false,
    pickerOpen:
      models.picker !== null ||
      conversations.conversationPicker ||
      conversations.clearPrompt ||
      branches.branch !== null ||
      branches.tree !== null ||
      branches.pendingBranch !== null ||
      branches.branching ||
      conversations.question !== null,
    sessionsEnabled: conversations.sessionsEnabled,
    onHelp: (text) => conversations.setSession((current) => localNotice(current, text)),
    onConfig: models.openCommands,
    onConversations: () => {
      void conversations.openConversationPicker()
    },
    onClear: conversations.requestClear,
    onNew: () => {
      void conversations.runSessionCommand('new')
    },
    onCompact: (instructions) => {
      void conversations.runSessionCommand('compact', instructions)
    },
    onFork: () => {
      void conversations.runSessionCommand('fork')
    },
    onBranch: () => {
      void branches.openBranch()
    },
    onTree: () => {
      void branches.openTree()
    },
    onError: (message) => conversations.setSession((current) => failTurn(current, message)),
    onSkill: turns.startSkillTurn,
  })
  const mention = useMention(
    conversations.session.busy ||
      models.picker !== null ||
      conversations.conversationPicker ||
      conversations.clearPrompt ||
      branches.branch !== null ||
      branches.tree !== null ||
      branches.pendingBranch !== null ||
      branches.branching ||
      conversations.question !== null ||
      slash.open,
    workspace,
  )

  useAppKeyboard({
    onQuit,
    slash,
    mention,
    conversations,
    branches,
    models,
    turns,
  })

  function onSubmit(
    text: string,
    images: ImageAttachment[],
    mode: 'submit' | 'queue' | 'steer',
  ): void {
    if (text === '/quit' && images.length === 0) {
      onQuit()
      return
    }
    if (images.length === 0 && slash.consume(text)) return
    turns.submitPrompt(text, images, mode)
  }

  return (
    <box
      style={{
        backgroundColor: theme.canvas,
        flexDirection: 'column',
        height: '100%',
        width: '100%',
      }}
    >
      <ConversationView session={conversations.session} slash={slash} mention={mention} />
      <AppOverlays
        models={models}
        conversations={conversations}
        branches={branches}
        turns={turns}
      />
      <Composer
        busy={conversations.session.busy}
        blocked={
          models.picker !== null ||
          conversations.conversationPicker ||
          conversations.clearPrompt ||
          conversations.clearing ||
          branches.branch !== null ||
          branches.tree !== null ||
          branches.pendingBranch !== null ||
          branches.branching ||
          conversations.question !== null
        }
        model={models.modelName}
        thinking={models.thinking}
        agentStatus={subAgentLabel(conversations.session.agents)}
        status={link}
        usage={conversations.session.usage}
        prefill={branches.branchDraft?.text}
        prefillImages={branches.branchDraft?.images}
        slash={slash.open}
        mention={mention.open}
        onDraft={(text, cursor) => {
          slash.onDraft(text)
          mention.onDraft(text, cursor)
        }}
        onSlashKey={slash.onSlashKey}
        onSlashEnter={slash.onSlashEnter}
        onMentionKey={mention.onKey}
        onMentionEnter={mention.onEnter}
        onSubmit={onSubmit}
        onNotice={(text) => conversations.setSession((current) => localNotice(current, text))}
      />
      {conversations.pendingCount > 0 ? (
        <text fg={theme.textFaint}>
          {`${conversations.pendingCount} pending prompt${conversations.pendingCount === 1 ? '' : 's'}`}
        </text>
      ) : null}
      {debugEnabled() ? <Fps /> : null}
    </box>
  )
}
