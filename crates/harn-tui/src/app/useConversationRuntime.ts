import {
  type Dispatch,
  type RefObject,
  type SetStateAction,
  useEffect,
  useRef,
  useState,
} from 'react'

import {
  emptySession,
  failTurn,
  type InputQuestion,
  localNotice,
  plain,
  type Session,
  sessionFromSnapshot,
} from '../features/chat'
import { type ConversationSnapshot, ConversationTurnState } from '../gen/harn_pb'
import { readConversationFocus, writeConversationFocus } from '../storage/conversation'
import {
  ClientError,
  clearConversations,
  compactSession,
  createConversation,
  EventStream,
  fetchConversation,
  focusConversation,
  forkSession,
  listConversations,
} from '../transport'

export const MAX_CACHED_CONVERSATIONS = 32

type ConversationTurnHost = {
  isRunning: (id: string) => boolean
  runningIds: () => ReadonlySet<string>
  onConversationSelected: (id: string) => void
  resumeTurn: (id: string, commandId: string) => void
  resetQuestionTracking: () => void
}

type ConversationModelHost = {
  onConversationSelected: (snapshot: ConversationSnapshot | null) => void
}

type ConversationBranchHost = {
  resetForConversation: () => void
}

export type ConversationRuntimeHost = {
  turns: ConversationTurnHost
  models: ConversationModelHost
  branches: ConversationBranchHost
}

export type ConversationRuntimeController = {
  session: Session
  setSession: Dispatch<SetStateAction<Session>>
  conversationId: string
  conversationIdRef: RefObject<string>
  summaries: Awaited<ReturnType<typeof listConversations>>['conversations']
  conversationPicker: boolean
  clearPrompt: boolean
  clearing: boolean
  sessionsEnabled: boolean
  question: InputQuestion | null
  questionRef: RefObject<InputQuestion | null>
  pendingCount: number
  runningIds: () => ReadonlySet<string>
  setSessionsEnabled: (enabled: boolean) => void
  bootstrapSessions: (options: SessionBootstrap) => Promise<boolean>
  resetWithoutSessions: () => void
  updateConversation: (id: string, update: (current: Session) => Session) => void
  cachedSnapshot: (id: string) => ConversationSnapshot | null
  selectedSnapshot: () => ConversationSnapshot | null
  loadSnapshot: (id?: string) => Promise<void>
  reloadAfterTurn: (id: string) => Promise<void>
  refreshConversations: () => Promise<void>
  selectConversation: (id: string) => Promise<void>
  openConversationPicker: () => Promise<void>
  closeConversationPicker: () => void
  requestClear: () => void
  cancelClear: () => void
  clearConversationHistory: () => Promise<void>
  runSessionCommand: (kind: 'new' | 'compact' | 'fork', instructions?: string) => Promise<void>
  setPendingCount: Dispatch<SetStateAction<number>>
  storeQuestion: (id: string, question: InputQuestion) => void
  clearStoredQuestion: (id: string) => void
  hideSelectedQuestion: () => void
  hideAnsweredQuestion: (id: string, requestId: string) => void
}

export type SessionBootstrap = {
  isAlive: () => boolean
  initialConversation?: string
  onFatal: (message: string) => void
  workspace: string
}

export function useConversationRuntime({
  url,
  link,
  workspace,
  host,
}: {
  url: string
  link: 'connected' | 'offline'
  workspace: string
  host: ConversationRuntimeHost
}): ConversationRuntimeController {
  const [session, setSession] = useState<Session>(emptySession)
  const [conversationId, setConversationId] = useState('')
  const [summaries, setSummaries] = useState<
    Awaited<ReturnType<typeof listConversations>>['conversations']
  >([])
  const [conversationPicker, setConversationPicker] = useState(false)
  const [clearPrompt, setClearPrompt] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [sessionsEnabled, setSessionsEnabledState] = useState(false)
  const [question, setQuestion] = useState<InputQuestion | null>(null)
  const [pendingCount, setPendingCount] = useState(0)
  const hostRef = useRef(host)
  hostRef.current = host
  const snapshotRef = useRef<ConversationSnapshot | null>(null)
  const conversationIdRef = useRef('')
  conversationIdRef.current = conversationId
  const sessionsRef = useRef(new Map<string, Session>())
  const snapshotsRef = useRef(new Map<string, ConversationSnapshot>())
  const questionsRef = useRef(new Map<string, InputQuestion>())
  const sessionsEnabledRef = useRef(false)
  sessionsEnabledRef.current = sessionsEnabled
  const pendingReload = useRef(false)
  const questionRef = useRef<InputQuestion | null>(null)
  questionRef.current = question
  const workspaceRef = useRef(workspace)
  workspaceRef.current = workspace

  useEffect(() => {
    if (conversationIdRef.current) cacheSession(conversationIdRef.current, session)
  }, [session])

  useEffect(() => {
    if (link !== 'connected' || !sessionsEnabled || !conversationId) return
    let alive = true
    const stop = new AbortController()
    let stream: EventStream | null = null
    void (async () => {
      try {
        const snapshot = snapshotsRef.current.get(conversationId)
        stream = await EventStream.open(
          url,
          conversationId,
          snapshot?.lastEventSeq ?? 0n,
          stop.signal,
        )
        while (alive) {
          const batch = await stream.nextBatch()
          if (batch === null || !alive) break
          for (const envelope of batch) {
            const event = envelope.event?.event
            if (event?.case === 'promptStarted') {
              const commandId = event.value.commandId
              if (commandId && !hostRef.current.turns.isRunning(conversationId)) {
                hostRef.current.turns.resumeTurn(conversationId, commandId)
              }
              continue
            }
            if (event?.case !== 'sessionChanged') continue
            try {
              await loadSnapshot(conversationId)
            } catch {
              // Keep the transcript already on screen.
            }
          }
        }
      } catch {
        // The connect effect reports an offline server.
      }
    })()
    return () => {
      alive = false
      stop.abort()
      void stream?.close()
    }
  }, [conversationId, link, sessionsEnabled, url])

  function cacheSession(id: string, value: Session): void {
    sessionsRef.current.set(id, value)
    while (sessionsRef.current.size > MAX_CACHED_CONVERSATIONS) {
      const candidate = [...sessionsRef.current.keys()].find(
        (key) => key !== conversationIdRef.current && !hostRef.current.turns.isRunning(key),
      )
      if (!candidate) break
      sessionsRef.current.delete(candidate)
      snapshotsRef.current.delete(candidate)
      questionsRef.current.delete(candidate)
    }
  }

  function updateConversation(id: string, update: (current: Session) => Session): void {
    const current = sessionsRef.current.get(id) ?? emptySession()
    const next = update(current)
    cacheSession(id, next)
    if (id === conversationIdRef.current) setSession(next)
  }

  async function loadSnapshot(id = conversationIdRef.current): Promise<void> {
    if (!sessionsEnabledRef.current || !id) return
    const snapshot = await fetchConversation(url, id)
    snapshotsRef.current.set(id, snapshot)
    if (id === conversationIdRef.current) snapshotRef.current = snapshot
    if (id === conversationIdRef.current) setPendingCount(snapshot.pendingPrompts.length)
    const cached = sessionsRef.current.get(id)
    if (cached?.busy) {
      if (id === conversationIdRef.current) pendingReload.current = true
      return
    }
    updateConversation(id, (current) => {
      if (current.busy) return current
      return snapshot.transcript
        ? sessionFromSnapshot(snapshot.transcript, snapshot.subAgents)
        : current
    })
  }

  async function reloadAfterTurn(id: string): Promise<void> {
    if (id !== conversationIdRef.current || !pendingReload.current) return
    pendingReload.current = false
    try {
      await loadSnapshot(id)
    } catch {
      // Keep the lines from this turn.
    }
  }

  async function refreshConversations(): Promise<void> {
    const list = await listConversations(url)
    setSummaries(list.conversations)
  }

  async function bootstrapSessions(options: SessionBootstrap): Promise<boolean> {
    const workspaceName = options.workspace.trim()
    workspaceRef.current = workspaceName
    const list = await listConversations(url)
    if (!options.isAlive()) return false
    setSummaries(list.conversations)
    if (
      options.initialConversation &&
      !list.conversations.some((item) => item.id === options.initialConversation)
    ) {
      options.onFatal(`conversation not found: ${options.initialConversation}`)
      return false
    }
    const savedFocus = readConversationFocus()
    const savedId =
      savedFocus && savedFocus.workspace === workspaceName ? savedFocus.conversationId : undefined
    const savedOk = savedId !== undefined && list.conversations.some((item) => item.id === savedId)
    let selected =
      options.initialConversation ?? (savedOk ? savedId : undefined) ?? list.conversations[0]?.id
    if (!selected) {
      selected = (await createConversation(url)).id
      await refreshConversations()
    }
    await selectConversation(selected)
    return true
  }

  async function selectConversation(id: string): Promise<void> {
    if (!id || id === conversationIdRef.current) {
      setConversationPicker(false)
      return
    }
    await focusConversation(url, id)
    const cached = sessionsRef.current.get(id)
    setConversationId(id)
    conversationIdRef.current = id
    const focusedWorkspace = workspaceRef.current.trim()
    if (focusedWorkspace) {
      try {
        writeConversationFocus({ workspace: focusedWorkspace, conversationId: id })
      } catch {
        // Keep the in-memory focus when the file cannot be written.
      }
    }
    setConversationPicker(false)
    hostRef.current.branches.resetForConversation()
    const snapshot = snapshotsRef.current.get(id)
    if (cached) {
      setSession(cached)
    } else if (snapshot) {
      const loaded = snapshot.transcript
        ? sessionFromSnapshot(snapshot.transcript, snapshot.subAgents)
        : emptySession()
      cacheSession(id, loaded)
      setSession(loaded)
    } else {
      setSession(emptySession())
      await loadSnapshot(id)
    }
    const selectedSnapshot = snapshotsRef.current.get(id)
    snapshotRef.current = selectedSnapshot ?? null
    setPendingCount(selectedSnapshot?.pendingPrompts.length ?? 0)
    setQuestion(questionsRef.current.get(id) ?? null)
    hostRef.current.turns.onConversationSelected(id)
    hostRef.current.models.onConversationSelected(selectedSnapshot ?? null)
    if (
      selectedSnapshot &&
      selectedSnapshot.turnState !== ConversationTurnState.IDLE &&
      selectedSnapshot.activeCommandId &&
      !hostRef.current.turns.isRunning(id)
    ) {
      hostRef.current.turns.resumeTurn(id, selectedSnapshot.activeCommandId)
    }
  }

  async function openConversationPicker(): Promise<void> {
    if (!sessionsEnabledRef.current) return
    try {
      await refreshConversations()
      setConversationPicker(true)
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'conversation list failed'
      setSession((current) => failTurn(current, message))
    }
  }

  async function clearConversationHistory(): Promise<void> {
    if (clearing || !sessionsEnabledRef.current) return
    if (hostRef.current.turns.runningIds().size > 0) {
      setClearPrompt(false)
      setSession((current) =>
        localNotice(current, 'Wait for active conversation turns to finish before clearing'),
      )
      return
    }
    setClearPrompt(false)
    setClearing(true)
    try {
      await clearConversations(url)
      sessionsRef.current.clear()
      snapshotsRef.current.clear()
      questionsRef.current.clear()
      hostRef.current.turns.resetQuestionTracking()
      snapshotRef.current = null
      setConversationId('')
      conversationIdRef.current = ''
      setSession(emptySession())
      setQuestion(null)
      const created = await createConversation(url)
      await refreshConversations()
      await selectConversation(created.id)
    } catch (err) {
      const message =
        err instanceof ClientError ? err.message : 'conversation history was not cleared'
      setSession((current) => failTurn(current, message))
    } finally {
      setClearing(false)
    }
  }

  async function runSessionCommand(
    kind: 'new' | 'compact' | 'fork',
    instructions = '',
  ): Promise<void> {
    const id = conversationIdRef.current
    if (hostRef.current.turns.isRunning(id) || !sessionsEnabledRef.current || !id) return
    try {
      if (kind === 'new') {
        const created = await createConversation(url)
        await refreshConversations()
        await selectConversation(created.id)
        return
      }
      const ack =
        kind === 'compact'
          ? await compactSession(url, id, instructions)
          : await forkSession(url, id)
      if (!ack.accepted) {
        setSession((current) => failTurn(current, plain(ack.error || 'rejected')))
        return
      }
      await refreshConversations()
      if (kind === 'fork' && ack.conversationId) {
        await selectConversation(ack.conversationId)
      } else {
        await loadSnapshot()
      }
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      setSession((current) => failTurn(current, message))
    }
  }

  function setSessionsEnabled(enabled: boolean): void {
    setSessionsEnabledState(enabled)
    sessionsEnabledRef.current = enabled
  }

  function resetWithoutSessions(): void {
    snapshotRef.current = null
    setSession(emptySession())
  }

  function storeQuestion(id: string, nextQuestion: InputQuestion): void {
    questionsRef.current.set(id, nextQuestion)
    if (id === conversationIdRef.current) setQuestion(nextQuestion)
  }

  function clearStoredQuestion(id: string): void {
    questionsRef.current.delete(id)
  }

  function hideAnsweredQuestion(id: string, requestId: string): void {
    if (conversationIdRef.current !== id) return
    setQuestion((visible) => (visible?.requestId === requestId ? null : visible))
  }

  return {
    session,
    setSession,
    conversationId,
    conversationIdRef,
    summaries,
    conversationPicker,
    clearPrompt,
    clearing,
    sessionsEnabled,
    question,
    questionRef,
    pendingCount,
    runningIds: () => hostRef.current.turns.runningIds(),
    setSessionsEnabled,
    bootstrapSessions,
    resetWithoutSessions,
    updateConversation,
    cachedSnapshot: (id) => snapshotsRef.current.get(id) ?? null,
    selectedSnapshot: () => snapshotRef.current,
    loadSnapshot,
    reloadAfterTurn,
    refreshConversations,
    selectConversation,
    openConversationPicker,
    closeConversationPicker: () => setConversationPicker(false),
    requestClear: () => setClearPrompt(true),
    cancelClear: () => setClearPrompt(false),
    clearConversationHistory,
    runSessionCommand,
    setPendingCount,
    storeQuestion,
    clearStoredQuestion,
    hideSelectedQuestion: () => setQuestion(null),
    hideAnsweredQuestion,
  }
}
