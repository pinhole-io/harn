import { ApprovalPrompt } from '../components/overlays/ApprovalPrompt'
import { BranchingModal } from '../components/overlays/BranchingModal'
import { BranchPicker } from '../components/overlays/BranchPicker'
import { BranchSummaryPicker } from '../components/overlays/BranchSummaryPicker'
import { ClearConversationsPrompt } from '../components/overlays/ClearConversationsPrompt'
import { ConversationPicker } from '../components/overlays/ConversationPicker'
import { ModelPicker } from '../components/overlays/ModelPicker'
import { PluginSettings } from '../components/overlays/PluginSettings'
import { QuestionPrompt } from '../components/overlays/QuestionPrompt'
import { failTurn } from '../features/chat'
import { ClientError } from '../transport'
import type { BranchNavigationController } from './useBranchNavigation'
import type { ConversationRuntimeController } from './useConversationRuntime'
import type { ModelSelectionController } from './useModelSelection'
import type { TurnRunnerController } from './useTurnRunner'

export type ActiveOverlay =
  | 'question'
  | 'clear'
  | 'branching'
  | 'branch-summary'
  | 'branch'
  | 'tree'
  | 'conversations'
  | 'plugins'
  | 'models'

export function activeOverlay(overlays: Record<ActiveOverlay, boolean>): ActiveOverlay | null {
  const priority: readonly ActiveOverlay[] = [
    'question',
    'clear',
    'branching',
    'branch-summary',
    'branch',
    'tree',
    'conversations',
    'plugins',
    'models',
  ]
  return priority.find((overlay) => overlays[overlay]) ?? null
}

type OverlayModels = Pick<
  ModelSelectionController,
  | 'applyThinking'
  | 'backToCommands'
  | 'changeSchedule'
  | 'chooseModel'
  | 'closePicker'
  | 'closePluginSettings'
  | 'enabled'
  | 'modelName'
  | 'openEnabled'
  | 'openModels'
  | 'openPluginSettings'
  | 'openReasoning'
  | 'picker'
  | 'pluginConfig'
  | 'reasoningLevels'
  | 'savePluginSetting'
  | 'saveShellHost'
  | 'saveSkipApprovals'
  | 'thinking'
  | 'toggleModel'
>

type OverlayConversations = Pick<
  ConversationRuntimeController,
  | 'cancelClear'
  | 'clearConversationHistory'
  | 'clearing'
  | 'clearPrompt'
  | 'closeConversationPicker'
  | 'conversationId'
  | 'conversationPicker'
  | 'openConversationPicker'
  | 'question'
  | 'runningIds'
  | 'selectConversation'
  | 'setSession'
  | 'summaries'
>

type OverlayBranches = Pick<
  BranchNavigationController,
  | 'applyBranch'
  | 'branch'
  | 'branching'
  | 'chooseBranch'
  | 'chooseTree'
  | 'closeBranch'
  | 'closePendingBranch'
  | 'closeTree'
  | 'pendingBranch'
  | 'summarizingBranch'
  | 'tree'
>

type OverlayTurns = Pick<TurnRunnerController, 'answerPendingQuestion'>

export function AppOverlays({
  models,
  conversations,
  branches,
  turns,
}: {
  models: OverlayModels
  conversations: OverlayConversations
  branches: OverlayBranches
  turns: OverlayTurns
}) {
  const visibleOverlay = activeOverlay({
    question: conversations.question !== null,
    clear: conversations.clearPrompt || conversations.clearing,
    branching: branches.branching,
    'branch-summary': branches.pendingBranch !== null,
    branch: branches.branch !== null,
    tree: branches.tree !== null,
    conversations: conversations.conversationPicker,
    plugins: models.pluginConfig !== null,
    models: models.picker !== null,
  })

  return (
    <>
      {visibleOverlay === 'models' && models.picker ? (
        <ModelPicker
          current={models.modelName}
          enabled={models.enabled}
          thinking={models.thinking}
          reasoningLevels={models.reasoningLevels}
          models={
            models.picker.page === 'models' || models.picker.page === 'enabled'
              ? models.picker.models
              : []
          }
          page={models.picker.page}
          canBack={models.picker.page === 'models' && models.picker.fromCommands}
          onBack={models.backToCommands}
          onClose={models.closePicker}
          onOpenEnabled={models.openEnabled}
          onOpenModels={() => models.openModels(true)}
          onOpenPluginSettings={() => models.openPluginSettings()}
          onOpenToolApprovals={() => models.openPluginSettings('core')}
          onOpenReasoning={models.openReasoning}
          onOpenConversations={() => {
            models.closePicker()
            void conversations.openConversationPicker()
          }}
          onSelect={models.chooseModel}
          onSelectReasoning={(level) => {
            models.closePicker()
            models.applyThinking(level)
          }}
          onToggleEnabled={models.toggleModel}
        />
      ) : null}
      {visibleOverlay === 'plugins' && models.pluginConfig ? (
        <PluginSettings
          view={models.pluginConfig.view}
          models={models.pluginConfig.models}
          schedules={models.pluginConfig.schedules}
          initialPage={models.pluginConfig.initialPage}
          onClose={models.closePluginSettings}
          onSave={models.savePluginSetting}
          onSaveSkipApprovals={models.saveSkipApprovals}
          onSaveShellHost={models.saveShellHost}
          onScheduleAction={models.changeSchedule}
        />
      ) : null}
      {visibleOverlay === 'conversations' && conversations.conversationPicker ? (
        <ConversationPicker
          summaries={conversations.summaries}
          currentId={conversations.conversationId}
          runningIds={conversations.runningIds()}
          onClose={conversations.closeConversationPicker}
          onSelect={(id) => {
            void conversations.selectConversation(id).catch((err) => {
              conversations.closeConversationPicker()
              const message = err instanceof ClientError ? err.message : 'conversation unavailable'
              conversations.setSession((current) => failTurn(current, message))
            })
          }}
        />
      ) : null}
      {visibleOverlay === 'branch' && branches.branch ? (
        <BranchPicker
          title="Branch"
          choices={branches.branch}
          onClose={branches.closeBranch}
          onSelect={branches.chooseBranch}
        />
      ) : null}
      {visibleOverlay === 'tree' && branches.tree ? (
        <BranchPicker
          title="Conversation tree"
          choices={branches.tree}
          onClose={branches.closeTree}
          onSelect={branches.chooseTree}
        />
      ) : null}
      {visibleOverlay === 'branch-summary' && branches.pendingBranch ? (
        <BranchSummaryPicker
          onClose={branches.closePendingBranch}
          onSelect={(summarize) => {
            void branches.applyBranch(summarize)
          }}
        />
      ) : null}
      {visibleOverlay === 'branching' ? (
        <BranchingModal summarize={branches.summarizingBranch} />
      ) : null}
      {visibleOverlay === 'clear' ? (
        <ClearConversationsPrompt
          clearing={conversations.clearing}
          onCancel={conversations.cancelClear}
          onConfirm={() => {
            void conversations.clearConversationHistory()
          }}
        />
      ) : null}
      {visibleOverlay === 'question' && conversations.question ? (
        conversations.question.kind === 'approval' ? (
          <ApprovalPrompt
            key={conversations.question.requestId}
            question={conversations.question}
            onAnswer={turns.answerPendingQuestion}
            onCancel={() => turns.answerPendingQuestion({ case: 'cancelled', value: true })}
          />
        ) : (
          <QuestionPrompt
            key={conversations.question.requestId}
            question={conversations.question}
            onAnswer={turns.answerPendingQuestion}
            onCancel={() => turns.answerPendingQuestion({ case: 'cancelled', value: true })}
          />
        )
      ) : null}
    </>
  )
}
