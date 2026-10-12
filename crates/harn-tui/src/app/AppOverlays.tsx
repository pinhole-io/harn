import { ApprovalPrompt } from '../components/overlays/ApprovalPrompt'
import { BranchingModal } from '../components/overlays/BranchingModal'
import { BranchPicker } from '../components/overlays/BranchPicker'
import { BranchSummaryPicker } from '../components/overlays/BranchSummaryPicker'
import { ClearConversationsPrompt } from '../components/overlays/ClearConversationsPrompt'
import { ConversationPicker } from '../components/overlays/ConversationPicker'
import { ModelPicker } from '../components/overlays/ModelPicker'
import { QuestionPrompt } from '../components/overlays/QuestionPrompt'
import type { BranchNavigationController } from './useBranchNavigation'
import type { ConversationRuntimeController } from './useConversationRuntime'
import type { ModelSelectionController } from './useModelSelection'
import type { TurnRunnerController } from './useTurnRunner'

type OverlayModels = Pick<
  ModelSelectionController,
  | 'applyThinking'
  | 'backToCommands'
  | 'chooseModel'
  | 'closePicker'
  | 'enabled'
  | 'modelName'
  | 'openEnabled'
  | 'openModels'
  | 'openReasoning'
  | 'picker'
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
  return (
    <>
      {models.picker ? (
        <ModelPicker
          current={models.modelName}
          enabled={models.enabled}
          thinking={models.thinking}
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
      {conversations.conversationPicker ? (
        <ConversationPicker
          summaries={conversations.summaries}
          currentId={conversations.conversationId}
          runningIds={conversations.runningIds()}
          onClose={conversations.closeConversationPicker}
          onSelect={(id) => {
            void conversations.selectConversation(id)
          }}
        />
      ) : null}
      {branches.branch ? (
        <BranchPicker
          title="Branch"
          choices={branches.branch}
          onClose={branches.closeBranch}
          onSelect={branches.chooseBranch}
        />
      ) : null}
      {branches.tree ? (
        <BranchPicker
          title="Conversation tree"
          choices={branches.tree}
          onClose={branches.closeTree}
          onSelect={branches.chooseTree}
        />
      ) : null}
      {branches.pendingBranch ? (
        <BranchSummaryPicker
          onClose={branches.closePendingBranch}
          onSelect={(summarize) => {
            void branches.applyBranch(summarize)
          }}
        />
      ) : null}
      {branches.branching ? <BranchingModal summarize={branches.summarizingBranch} /> : null}
      {conversations.clearPrompt || conversations.clearing ? (
        <ClearConversationsPrompt
          clearing={conversations.clearing}
          onCancel={conversations.cancelClear}
          onConfirm={() => {
            void conversations.clearConversationHistory()
          }}
        />
      ) : null}
      {conversations.question ? (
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
