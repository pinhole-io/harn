import { useEffect, useRef, useState } from 'react'

import { type ImageAttachment } from '../features/attachments'
import {
  type BranchChoice,
  branchChoices,
  failTurn,
  localNotice,
  plain,
  treeChoices,
} from '../features/chat'
import { branchSession, ClientError } from '../transport'
import type { ConversationRuntimeController } from './useConversationRuntime'

export type BranchDraft = {
  text: string
  images: ImageAttachment[]
}

export type BranchNavigationController = {
  branch: BranchChoice[] | null
  tree: BranchChoice[] | null
  pendingBranch: BranchChoice | null
  branching: boolean
  summarizingBranch: boolean
  branchDraft: BranchDraft | null
  openBranch: () => Promise<void>
  openTree: () => Promise<void>
  closeBranch: () => void
  closeTree: () => void
  closePendingBranch: () => void
  chooseBranch: (choice: BranchChoice) => void
  chooseTree: (choice: BranchChoice) => void
  applyBranch: (summarize: boolean) => Promise<void>
  resetForConversation: () => void
  clearDraft: () => void
}

type BranchRuntime = Pick<
  ConversationRuntimeController,
  | 'conversationIdRef'
  | 'loadSnapshot'
  | 'refreshConversations'
  | 'selectedSnapshot'
  | 'sessionsEnabled'
  | 'setSession'
>

export function useBranchNavigation({
  url,
  busy,
  runtime,
  isBusy,
}: {
  url: string
  busy: boolean
  runtime: BranchRuntime
  isBusy: () => boolean
}): BranchNavigationController {
  const [branch, setBranch] = useState<BranchChoice[] | null>(null)
  const [tree, setTree] = useState<BranchChoice[] | null>(null)
  const [pendingBranch, setPendingBranch] = useState<BranchChoice | null>(null)
  const [branching, setBranching] = useState(false)
  const [summarizingBranch, setSummarizingBranch] = useState(false)
  const [branchDraft, setBranchDraft] = useState<BranchDraft | null>(null)
  const isBusyRef = useRef(isBusy)
  isBusyRef.current = isBusy

  useEffect(() => {
    if (!busy) return
    setBranch(null)
    setTree(null)
    setPendingBranch(null)
  }, [busy])

  async function openBranch(): Promise<void> {
    if (isBusyRef.current() || !runtime.sessionsEnabled) return
    try {
      if (!runtime.selectedSnapshot()) await runtime.loadSnapshot()
      const snapshot = runtime.selectedSnapshot()
      if (!snapshot) return
      const choices = snapshot.transcript ? branchChoices(snapshot.transcript) : []
      if (choices.length === 0) {
        runtime.setSession((current) => localNotice(current, 'No messages to branch from'))
        return
      }
      setBranch(choices)
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      runtime.setSession((current) => failTurn(current, message))
    }
  }

  async function openTree(): Promise<void> {
    if (isBusyRef.current() || !runtime.sessionsEnabled) return
    try {
      if (!runtime.selectedSnapshot()) await runtime.loadSnapshot()
      const snapshot = runtime.selectedSnapshot()
      if (!snapshot) return
      const choices = snapshot.transcript ? treeChoices(snapshot.transcript) : []
      if (choices.length === 0) {
        runtime.setSession((current) =>
          localNotice(current, 'No messages in the conversation tree'),
        )
        return
      }
      setTree(choices)
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      runtime.setSession((current) => failTurn(current, message))
    }
  }

  function chooseBranch(choice: BranchChoice): void {
    setBranch(null)
    if (isBusyRef.current()) return
    setPendingBranch(choice)
  }

  function chooseTree(choice: BranchChoice): void {
    setTree(null)
    if (isBusyRef.current()) return
    setPendingBranch(choice)
  }

  async function applyBranch(summarize: boolean): Promise<void> {
    const choice = pendingBranch
    setPendingBranch(null)
    if (!choice || isBusyRef.current()) return
    const selected = runtime
      .selectedSnapshot()
      ?.transcript?.entries.find((entry) => entry.id === choice.id)
    if (!selected) {
      runtime.setSession((current) => failTurn(current, 'branch message not found'))
      return
    }
    setBranching(true)
    setSummarizingBranch(summarize)
    try {
      const ack = await branchSession(url, runtime.conversationIdRef.current, choice.id, summarize)
      if (!ack.accepted) {
        runtime.setSession((current) => failTurn(current, plain(ack.error || 'rejected')))
        return
      }
      await runtime.loadSnapshot()
      await runtime.refreshConversations()
      setBranchDraft(
        selected.body.case === 'user'
          ? {
              text: selected.body.value.text,
              images: selected.body.value.images.map((image) => ({
                data: image.data.slice(),
                mediaType: image.mediaType,
                filename: image.filename,
              })),
            }
          : null,
      )
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      runtime.setSession((current) => failTurn(current, message))
    } finally {
      setBranching(false)
      setSummarizingBranch(false)
    }
  }

  function resetForConversation(): void {
    setBranch(null)
    setTree(null)
    setPendingBranch(null)
    setBranchDraft(null)
  }

  return {
    branch,
    tree,
    pendingBranch,
    branching,
    summarizingBranch,
    branchDraft,
    openBranch,
    openTree,
    closeBranch: () => setBranch(null),
    closeTree: () => setTree(null),
    closePendingBranch: () => setPendingBranch(null),
    chooseBranch,
    chooseTree,
    applyBranch,
    resetForConversation,
    clearDraft: () => setBranchDraft(null),
  }
}
