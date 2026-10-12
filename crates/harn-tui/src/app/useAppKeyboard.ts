import { useKeyboard } from '@opentui/react'
import type { RefObject } from 'react'

import type { BranchNavigationController } from './useBranchNavigation'
import type { ConversationRuntimeController } from './useConversationRuntime'
import type { ModelSelectionController } from './useModelSelection'
import type { TurnRunnerController } from './useTurnRunner'

export function isTurnCancelKey(name: string): boolean {
  return name === 'escape' || name === 'esc'
}

type KeyboardCompletion = {
  openRef: RefObject<boolean>
  hold: () => void
}

type KeyboardConversations = Pick<
  ConversationRuntimeController,
  'clearing' | 'clearPrompt' | 'conversationPicker' | 'question' | 'closeConversationPicker'
>

type KeyboardBranches = Pick<
  BranchNavigationController,
  'branch' | 'branching' | 'pendingBranch' | 'tree'
>

type KeyboardModels = Pick<
  ModelSelectionController,
  | 'closePicker'
  | 'closePluginSettings'
  | 'isPickerOpen'
  | 'isPluginOpen'
  | 'openCommands'
  | 'openModels'
>

type KeyboardTurns = Pick<
  TurnRunnerController,
  'busyRef' | 'cancelActiveSubAgent' | 'cancelSelectedTurn' | 'resumeInterruptedSubAgent'
>

export type AppKeyboardHost = {
  onQuit: () => void
  slash: KeyboardCompletion
  mention: KeyboardCompletion
  conversations: KeyboardConversations
  branches: KeyboardBranches
  models: KeyboardModels
  turns: KeyboardTurns
}

export function useAppKeyboard({
  onQuit,
  slash,
  mention,
  conversations,
  branches,
  models,
  turns,
}: AppKeyboardHost): void {
  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.ctrl && key.name === 'c') {
      if (turns.busyRef.current) turns.cancelSelectedTurn()
      onQuit()
      return
    }
    if (key.ctrl && key.name === '.') {
      if (
        conversations.conversationPicker ||
        conversations.clearPrompt ||
        conversations.clearing ||
        branches.branch !== null ||
        branches.tree !== null ||
        branches.pendingBranch !== null ||
        branches.branching ||
        conversations.question !== null
      )
        return
      key.preventDefault()
      slash.hold()
      mention.hold()
      if (conversations.conversationPicker) conversations.closeConversationPicker()
      else if (models.isPluginOpen()) models.closePluginSettings()
      else if (models.isPickerOpen()) models.closePicker()
      else models.openCommands()
      return
    }
    if (
      models.isPickerOpen() ||
      models.isPluginOpen() ||
      conversations.conversationPicker ||
      conversations.clearPrompt ||
      conversations.clearing ||
      branches.branch !== null ||
      branches.tree !== null ||
      branches.pendingBranch !== null ||
      branches.branching ||
      conversations.question !== null ||
      slash.openRef.current ||
      mention.openRef.current
    )
      return
    if (turns.busyRef.current && isTurnCancelKey(key.name)) {
      key.preventDefault()
      turns.cancelSelectedTurn()
      return
    }
    if (key.ctrl && key.name === 'a') {
      if (turns.cancelActiveSubAgent()) key.preventDefault()
      return
    }
    if (key.ctrl && key.name === 'r') {
      if (turns.resumeInterruptedSubAgent()) key.preventDefault()
      return
    }
    if (key.name === 'tab' && !key.ctrl && !key.shift) {
      key.preventDefault()
      models.openModels(false)
    }
  })
}
