import { useKeyboard, useRenderer } from '@opentui/react'
import { useEffect, useRef, useState } from 'react'
import { Composer } from '../components/composer/Composer'
import { ApprovalPrompt } from '../components/overlays/ApprovalPrompt'
import { BranchingModal } from '../components/overlays/BranchingModal'
import { BranchPicker } from '../components/overlays/BranchPicker'
import { BranchSummaryPicker } from '../components/overlays/BranchSummaryPicker'
import { ClearConversationsPrompt } from '../components/overlays/ClearConversationsPrompt'
import { ConversationPicker } from '../components/overlays/ConversationPicker'
import { ModelPicker } from '../components/overlays/ModelPicker'
import { PluginSettings } from '../components/overlays/PluginSettings'
import { QuestionPrompt } from '../components/overlays/QuestionPrompt'
import { SlashPanel } from '../components/panels/SlashPanel'
import { subAgentLabel } from '../components/panels/SubAgents'
import { Transcript } from '../components/transcript/Transcript'
import { type ImageAttachment, imageDisplayText } from '../features/attachments'
import {
  applyView,
  type BranchChoice,
  beginTurn,
  branchChoices,
  emptySession,
  failTurn,
  type InputQuestion,
  localNotice,
  noteCommand,
  plain,
  promptProblem,
  type Session,
  sessionFromSnapshot,
  treeChoices,
  viewEvent,
} from '../features/chat'
import { useSlash } from '../features/commands/useSlash'
import { useMention } from '../features/mentions/useMention'
import { availableModels, toggleEnabled } from '../features/models/models'
import { reasoningForModel } from '../features/models/reasoning'
import type { DispatchSchedule, ScheduleAction } from '../features/plugins/schedules'
import { type ConfigView, ConversationTurnState, SubAgentState } from '../gen/harn_pb'
import type { HerdrReporter } from '../platform/herdr'
import { debug, debugEnabled, info, warn } from '../platform/log'
import { EMPTY_PROMPT, fpsLabel } from '../rendering/labels'
import { theme } from '../rendering/theme'
import { readEnabledModels, writeEnabledModels } from '../storage/enabledModels'
import {
  readConversationFocus,
  writeConversationFocus,
} from '../storage/conversation'
import { choiceToSend, keptModel, readSelection, writeSelection } from '../storage/selection'
import {
  answerQuestion,
  branchSession,
  ClientError,
  cancel,
  cancelAgent,
  clearConversations,
  compactSession,
  createConversation,
  EventStream,
  fetchConfig,
  fetchConversation,
  fetchInfo,
  focusConversation,
  forkSession,
  isAbort,
  listConversations,
  listModels,
  listSchedules,
  queuePrompt,
  resumeAgent,
  setModel,
  setThinking,
  steerPrompt,
  submit,
  updateCoreConfig,
  updatePluginSetting,
  updateSchedule,
} from '../transport'
import { openEventStreamWithRetry } from '../transport/reconnect'

function paint(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0)
  })
}

/** How long to wait for the server to finish a cancelled turn before force-abort. */
const CANCEL_GRACE_MS = 5_000
/** Retries when submit loses a race with a turn that is still winding down. */
const SUBMIT_BUSY_RETRIES = 40
const SUBMIT_BUSY_DELAY_MS = 250

function delay(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.reject(new DOMException('aborted', 'AbortError'))
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    const onAbort = (): void => {
      clearTimeout(timer)
      reject(new DOMException('aborted', 'AbortError'))
    }
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

/** Submit, retrying while the previous turn is still winding down after cancel. */
async function submitWhenIdle(
  baseUrl: string,
  conversationId: string,
  text: string,
  images: readonly ImageAttachment[],
  signal?: AbortSignal,
): Promise<Awaited<ReturnType<typeof submit>>> {
  let ack = await submit(baseUrl, conversationId, text, images, signal)
  for (let attempt = 0; attempt < SUBMIT_BUSY_RETRIES; attempt += 1) {
    if (ack.accepted || ack.error.trim() !== 'turn in progress') return ack
    // Nudge the server to drop a stuck or cancelling turn.
    await cancel(baseUrl, conversationId, signal).catch(() => undefined)
    await delay(SUBMIT_BUSY_DELAY_MS, signal)
    ack = await submit(baseUrl, conversationId, text, images, signal)
  }
  return ack
}

async function reconnectEventStream(
  baseUrl: string,
  conversationId: string,
  after: bigint,
  signal: AbortSignal,
): Promise<EventStream> {
  return openEventStreamWithRetry(
    () => EventStream.open(baseUrl, conversationId, after, signal),
    signal,
  )
}

const FPS_POLL_MS = 1000
const MAX_CACHED_CONVERSATIONS = 32

export function isTurnCancelKey(name: string): boolean {
  return name === 'escape' || name === 'esc'
}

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

function Fps() {
  const renderer = useRenderer()
  const [fps, setFps] = useState(0)

  useEffect(() => {
    let frames = renderer.getStats().frameCount
    const timer = setInterval(() => {
      const stats = renderer.getStats()
      const next = stats.frameCount === frames ? 0 : stats.fps
      frames = stats.frameCount
      setFps((current) => (current === next ? current : next))
    }, FPS_POLL_MS)
    return () => {
      clearInterval(timer)
    }
  }, [renderer])

  return (
    <box
      style={{
        backgroundColor: theme.canvas,
        height: 1,
        position: 'absolute',
        right: 1,
        top: 0,
      }}
    >
      <text fg={theme.textFaint}>{fpsLabel(fps)}</text>
    </box>
  )
}

interface AppProps {
  url: string
  herdr: HerdrReporter
  initialConversation?: string
  onFatal: (message: string) => void
  onQuit: () => void
}

export function App({ url, herdr, initialConversation, onFatal, onQuit }: AppProps) {
  const [session, setSession] = useState<Session>(emptySession)
  const [conversationId, setConversationId] = useState('')
  const [summaries, setSummaries] = useState<
    Awaited<ReturnType<typeof listConversations>>['conversations']
  >([])
  const [conversationPicker, setConversationPicker] = useState(false)
  const [clearPrompt, setClearPrompt] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [link, setLink] = useState<'connected' | 'offline'>('offline')
  const [sessionsEnabled, setSessionsEnabled] = useState(false)
  const [modelName, setModelName] = useState('')
  const [thinking, setThinkingName] = useState('none')
  const [enabled, setEnabled] = useState<string[] | null>(() => readEnabledModels())
  const [pluginConfig, setPluginConfig] = useState<{
    view: ConfigView
    models: string[]
    schedules: DispatchSchedule[]
    initialPage: 'plugins' | 'core'
  } | null>(null)
  const [picker, setPicker] = useState<
    | { page: 'commands' }
    | { page: 'models'; models: string[]; fromCommands: boolean }
    | { page: 'enabled'; models: string[] }
    | { page: 'reasoning' }
    | null
  >(null)
  const busyRef = useRef(false)
  const cancellingRef = useRef(false)
  const cancelRef = useRef<(() => void) | null>(null)
  const pickerRef = useRef(picker)
  pickerRef.current = picker
  const enabledRef = useRef(enabled)
  enabledRef.current = enabled
  const thinkingRef = useRef(thinking)
  thinkingRef.current = thinking
  const modelRef = useRef(modelName)
  modelRef.current = modelName
  const serverDefaultsRef = useRef({ model: '', thinking: 'none' })
  const picked = useRef(false)
  const listing = useRef(false)
  const openGen = useRef(0)
  const [workspace, setWorkspace] = useState('')
  const workspaceRef = useRef('')
  const [branch, setBranch] = useState<BranchChoice[] | null>(null)
  const [tree, setTree] = useState<BranchChoice[] | null>(null)
  const [pendingBranch, setPendingBranch] = useState<BranchChoice | null>(null)
  const [branching, setBranching] = useState(false)
  const [summarizingBranch, setSummarizingBranch] = useState(false)
  const [branchDraft, setBranchDraft] = useState<{
    text: string
    images: ImageAttachment[]
  } | null>(null)
  const [question, setQuestion] = useState<InputQuestion | null>(null)
  const [pendingCount, setPendingCount] = useState(0)
  const snapshotRef = useRef<Awaited<ReturnType<typeof fetchConversation>> | null>(null)
  const conversationIdRef = useRef('')
  conversationIdRef.current = conversationId
  const sessionsRef = useRef(new Map<string, Session>())
  const snapshotsRef = useRef(new Map<string, Awaited<ReturnType<typeof fetchConversation>>>())
  const runnersRef = useRef(new Map<string, AbortController>())
  const questionsRef = useRef(new Map<string, InputQuestion>())
  const answeredQuestionsRef = useRef(new Map<string, Set<string>>())
  const sessionsEnabledRef = useRef(false)
  sessionsEnabledRef.current = sessionsEnabled
  const pendingReload = useRef(false)
  const questionRef = useRef<InputQuestion | null>(null)
  questionRef.current = question
  const answeringQuestion = useRef<string | null>(null)

  useEffect(() => {
    if (conversationIdRef.current) cacheSession(conversationIdRef.current, session)
  }, [session])
  useEffect(() => {
    const blocked = question !== null
    void herdr.report({
      state: blocked ? 'blocked' : session.busy ? 'working' : 'idle',
      conversationId: conversationId || undefined,
      message: blocked
        ? question.kind === 'approval'
          ? 'Approval required'
          : 'Input required'
        : undefined,
      url,
    })
  }, [conversationId, herdr, question, session.busy, url])
  const slash = useSlash({
    busy: false,
    pickerOpen:
      picker !== null ||
      pluginConfig !== null ||
      conversationPicker ||
      clearPrompt ||
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null,
    workspace,
    sessionsEnabled,
    onHelp: (text) => setSession((current) => localNotice(current, text)),
    onConfig: openCommands,
    onConversations: () => {
      void openConversationPicker()
    },
    onClear: () => {
      setClearPrompt(true)
    },
    onNew: () => {
      void runSessionCommand('new')
    },
    onCompact: (instructions) => {
      void runSessionCommand('compact', instructions)
    },
    onFork: () => {
      void runSessionCommand('fork')
    },
    onBranch: () => {
      void openBranch()
    },
    onTree: () => {
      void openTree()
    },
    onError: (message) => setSession((current) => failTurn(current, message)),
    onSkill: (display, submitted) => {
      if (busyRef.current) return
      busyRef.current = true
      void runTurn(display, submitted)
    },
  })
  const mention = useMention(
    session.busy ||
      picker !== null ||
      pluginConfig !== null ||
      conversationPicker ||
      clearPrompt ||
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null ||
      slash.open,
    workspace,
  )

  function updateConversation(id: string, update: (current: Session) => Session): void {
    const current = sessionsRef.current.get(id) ?? emptySession()
    const next = update(current)
    cacheSession(id, next)
    if (id === conversationIdRef.current) setSession(next)
  }

  function cacheSession(id: string, value: Session): void {
    sessionsRef.current.set(id, value)
    while (sessionsRef.current.size > MAX_CACHED_CONVERSATIONS) {
      const candidate = [...sessionsRef.current.keys()].find(
        (key) => key !== conversationIdRef.current && !runnersRef.current.has(key),
      )
      if (!candidate) break
      sessionsRef.current.delete(candidate)
      snapshotsRef.current.delete(candidate)
      questionsRef.current.delete(candidate)
    }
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

  async function refreshConversations(): Promise<void> {
    const list = await listConversations(url)
    setSummaries(list.conversations)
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
    setBranch(null)
    setTree(null)
    setPendingBranch(null)
    setBranchDraft(null)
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
    const runner = runnersRef.current.get(id)
    busyRef.current = Boolean(runner)
    cancelRef.current = runner ? () => runner.abort() : null
    const settings = selectedSnapshot ? snapshotSettings(selectedSnapshot) : null
    const model = readSelection()?.model ?? settings?.model ?? serverDefaultsRef.current.model
    const level = settings?.thinking ?? serverDefaultsRef.current.thinking
    modelRef.current = model
    thinkingRef.current = level
    setModelName(model)
    setThinkingName(level)
    if (
      selectedSnapshot &&
      selectedSnapshot.turnState !== ConversationTurnState.IDLE &&
      selectedSnapshot.activeCommandId &&
      !runnersRef.current.has(id)
    ) {
      void runTurn('', '', id, selectedSnapshot.activeCommandId)
    }
  }

  function snapshotSettings(snapshot: Awaited<ReturnType<typeof fetchConversation>>): {
    model?: string
    thinking?: string
  } {
    const settings: { model?: string; thinking?: string } = {}
    for (const entry of snapshot.transcript?.entries ?? []) {
      if (entry.body.case === 'modelChange') settings.model = entry.body.value.model
      if (entry.body.case === 'thinkingChange') {
        settings.thinking = entry.body.value.thinkingLevel
      }
    }
    return settings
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

  async function runClearConversations(): Promise<void> {
    if (clearing || !sessionsEnabledRef.current) return
    if (runnersRef.current.size > 0) {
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
      answeredQuestionsRef.current.clear()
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
    if (busyRef.current || !sessionsEnabledRef.current || !conversationIdRef.current) return
    try {
      if (kind === 'new') {
        const created = await createConversation(url)
        await refreshConversations()
        await selectConversation(created.id)
        return
      }
      const ack =
        kind === 'compact'
          ? await compactSession(url, conversationIdRef.current, instructions)
          : await forkSession(url, conversationIdRef.current)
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

  async function openBranch(): Promise<void> {
    if (busyRef.current || !sessionsEnabledRef.current) return
    try {
      if (!snapshotRef.current) await loadSnapshot()
      const snapshot = snapshotRef.current
      if (!snapshot) return
      const choices = snapshot.transcript ? branchChoices(snapshot.transcript) : []
      if (choices.length === 0) {
        setSession((current) => localNotice(current, 'No messages to branch from'))
        return
      }
      setBranch(choices)
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      setSession((current) => failTurn(current, message))
    }
  }

  async function openTree(): Promise<void> {
    if (busyRef.current || !sessionsEnabledRef.current) return
    try {
      if (!snapshotRef.current) await loadSnapshot()
      const snapshot = snapshotRef.current
      if (!snapshot) return
      const choices = snapshot.transcript ? treeChoices(snapshot.transcript) : []
      if (choices.length === 0) {
        setSession((current) => localNotice(current, 'No messages in the conversation tree'))
        return
      }
      setTree(choices)
    } catch (err) {
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      setSession((current) => failTurn(current, message))
    }
  }

  function chooseBranch(choice: BranchChoice): void {
    setBranch(null)
    if (busyRef.current) return
    setPendingBranch(choice)
  }

  function chooseTree(choice: BranchChoice): void {
    setTree(null)
    if (busyRef.current) return
    setPendingBranch(choice)
  }

  async function applyBranch(summarize: boolean): Promise<void> {
    const choice = pendingBranch
    setPendingBranch(null)
    if (!choice || busyRef.current) return
    const selected = snapshotRef.current?.transcript?.entries.find(
      (entry) => entry.id === choice.id,
    )
    if (!selected) {
      setSession((current) => failTurn(current, 'branch message not found'))
      return
    }
    setBranching(true)
    setSummarizingBranch(summarize)
    try {
      const ack = await branchSession(url, conversationIdRef.current, choice.id, summarize)
      if (!ack.accepted) {
        setSession((current) => failTurn(current, plain(ack.error || 'rejected')))
        return
      }
      await loadSnapshot()
      await refreshConversations()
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
      setSession((current) => failTurn(current, message))
    } finally {
      setBranching(false)
      setSummarizingBranch(false)
    }
  }

  useEffect(() => {
    let alive = true
    const saved = readSelection()
    void fetchInfo(url)
      .then(async (server) => {
        if (!alive) return
        setLink('connected')
        serverDefaultsRef.current = {
          model: server.model,
          thinking: server.thinking.trim() || 'none',
        }
        setSessionsEnabled(server.sessionsEnabled)
        sessionsEnabledRef.current = server.sessionsEnabled
        if (server.workspace.trim()) {
          workspaceRef.current = server.workspace.trim()
          setWorkspace(server.workspace)
        }
        if (server.sessionsEnabled) {
          try {
            const list = await listConversations(url)
            if (!alive) return
            setSummaries(list.conversations)
            if (
              initialConversation &&
              !list.conversations.some((item) => item.id === initialConversation)
            ) {
              onFatal(`conversation not found: ${initialConversation}`)
              return
            }
            const workspace = server.workspace.trim()
            const savedFocus = readConversationFocus()
            const savedId =
              savedFocus && savedFocus.workspace === workspace
                ? savedFocus.conversationId
                : undefined
            const savedOk =
              savedId !== undefined &&
              list.conversations.some((item) => item.id === savedId)
            let selected =
              initialConversation ?? (savedOk ? savedId : undefined) ?? list.conversations[0]?.id
            if (!selected) {
              selected = (await createConversation(url)).id
              await refreshConversations()
            }
            await selectConversation(selected)
          } catch {
            if (!alive) return
            if (initialConversation) {
              onFatal(`conversation not loaded: ${initialConversation}`)
            } else {
              setSession((current) => failTurn(current, 'conversation not loaded'))
            }
          }
        } else {
          if (initialConversation) {
            onFatal('conversation sessions are disabled')
            return
          }
          snapshotRef.current = null
          setSession(emptySession())
        }
        if (!alive) return
        if (picked.current) {
          const model = keptModel(modelRef.current, saved?.model, server.model)
          if (model && model !== server.model) {
            const ack = await setModel(url, conversationIdRef.current, model)
            if (!alive) return
            if (ack.accepted) {
              modelRef.current = model
              setModelName(model)
            }
          } else if (!modelRef.current && model) {
            modelRef.current = model
            setModelName(model)
          }
          return
        }
        let model = server.model
        let thinking = server.thinking.trim() || 'none'
        try {
          if (saved?.model && saved.model !== model) {
            const ack = await setModel(url, conversationIdRef.current, saved.model)
            if (!alive || picked.current) return
            if (ack.accepted) model = saved.model
          }
          const level = reasoningForModel(model, saved?.thinking ?? thinking)
          if (saved && level !== thinking) {
            const ack = await setThinking(url, conversationIdRef.current, level)
            if (!alive || picked.current) return
            if (ack.accepted) thinking = level
          }
        } catch {
          if (alive) setSession((current) => failTurn(current, 'model choice not restored'))
        }
        if (!alive || picked.current) return
        setModelName(model)
        setThinkingName(thinking)
      })
      .catch(() => {
        if (alive) setLink('offline')
      })
    return () => {
      alive = false
    }
  }, [url])

  useEffect(() => {
    return () => {
      for (const runner of runnersRef.current.values()) runner.abort()
      runnersRef.current.clear()
    }
  }, [url])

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
              if (commandId && !runnersRef.current.has(conversationId)) {
                void runTurn('', '', conversationId, commandId)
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

  useEffect(() => {
    if (!session.busy) return
    openGen.current += 1
    setPicker(null)
    setBranch(null)
    setTree(null)
    setPendingBranch(null)
    answeringQuestion.current = null
  }, [session.busy])

  function closePicker(): void {
    openGen.current += 1
    setPicker(null)
  }

  function remember(model: string, thinking: string): void {
    try {
      writeSelection({ model, thinking })
    } catch {
      setSession((current) => failTurn(current, 'model choice not saved'))
    }
  }

  function choose(id: string): void {
    picked.current = true
    closePicker()
    void setModel(url, conversationIdRef.current, id)
      .then((ack) => {
        if (!ack.accepted) {
          setSession((current) => failTurn(current, plain(ack.error || 'model rejected')))
          return
        }
        modelRef.current = id
        setModelName(id)
        const level = reasoningForModel(id, thinkingRef.current)
        if (level === thinkingRef.current) remember(id, level)
        else applyThinking(level)
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'model rejected'
        setSession((current) => failTurn(current, message))
      })
  }

  function applyThinking(level: string): void {
    picked.current = true
    const model = keptModel(modelRef.current, readSelection()?.model, '')
    void (async () => {
      try {
        if (model) {
          const modelAck = await setModel(url, conversationIdRef.current, model)
          if (!modelAck.accepted) {
            setSession((current) => failTurn(current, plain(modelAck.error || 'model rejected')))
            return
          }
          modelRef.current = model
          setModelName(model)
        }
        const ack = await setThinking(url, conversationIdRef.current, level)
        if (!ack.accepted) {
          if (model) remember(model, thinkingRef.current)
          setSession((current) => failTurn(current, plain(ack.error || 'thinking rejected')))
          return
        }
        thinkingRef.current = level
        setThinkingName(level)
        if (model) remember(model, level)
      } catch (err: unknown) {
        const message = err instanceof ClientError ? err.message : 'thinking rejected'
        setSession((current) => failTurn(current, message))
      }
    })()
  }

  function openCommands(): void {
    if (pickerRef.current) return
    setPicker({ page: 'commands' })
  }

  function openPluginSettings(initialPage: 'plugins' | 'core' = 'plugins'): void {
    if (listing.current) return
    const gen = openGen.current
    listing.current = true
    void Promise.all([fetchConfig(url), listModels(url).catch(() => null)])
      .then(async ([view, catalog]) => {
        if (gen !== openGen.current) return
        const dispatcherEnabled = view.plugins.some(
          (plugin) => plugin.id === 'dispatcher' && plugin.enabled,
        )
        const schedules = dispatcherEnabled ? await listSchedules(url) : []
        if (gen !== openGen.current) return
        setPicker(null)
        setPluginConfig({ view, models: catalog?.models ?? [], schedules, initialPage })
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'plugin settings failed'
        setSession((current) => failTurn(current, message))
      })
      .finally(() => {
        listing.current = false
      })
  }

  async function savePluginSetting(
    pluginId: string,
    key: string,
    value: Parameters<typeof updatePluginSetting>[3],
  ): Promise<void> {
    const result = await updatePluginSetting(url, pluginId, key, value)
    if (!result.saved || !result.restartRequired) throw new Error('setting save failed')
    const view = await fetchConfig(url)
    setPluginConfig((current) => (current ? { ...current, view } : null))
  }

  async function saveSkipApprovals(skipApprovals: boolean): Promise<void> {
    const result = await updateCoreConfig(url, { skipApprovals })
    if (!result.saved || !result.restartRequired) throw new Error('setting save failed')
    const view = await fetchConfig(url)
    setPluginConfig((current) => (current ? { ...current, view } : null))
  }

  async function saveShellHost(shellHost: boolean): Promise<void> {
    const result = await updateCoreConfig(url, { shellHost })
    if (!result.saved || !result.restartRequired) throw new Error('setting save failed')
    const view = await fetchConfig(url)
    setPluginConfig((current) => (current ? { ...current, view } : null))
  }

  async function changeSchedule(id: string, action: ScheduleAction): Promise<void> {
    await updateSchedule(url, id, action)
    const schedules = await listSchedules(url)
    setPluginConfig((current) => (current ? { ...current, schedules } : null))
  }

  function openModels(fromCommands: boolean): void {
    if (busyRef.current || listing.current) return
    if (!fromCommands && pickerRef.current) return
    const gen = openGen.current
    listing.current = true
    void listModels(url)
      .then((list) => {
        if (gen !== openGen.current || busyRef.current) return
        const models = availableModels(list.models, enabledRef.current)
        if (models.length === 0) {
          setSession((current) => failTurn(current, 'no models'))
          return
        }
        setPicker({ page: 'models', models, fromCommands })
      })
      .catch((err: unknown) => {
        if (gen !== openGen.current) return
        const message = err instanceof ClientError ? err.message : 'model list failed'
        setSession((current) => failTurn(current, message))
      })
      .finally(() => {
        listing.current = false
      })
  }

  function openEnabled(): void {
    if (busyRef.current || listing.current) return
    const gen = openGen.current
    listing.current = true
    void listModels(url)
      .then((list) => {
        if (gen !== openGen.current || busyRef.current) return
        if (list.models.length === 0) {
          setSession((current) => failTurn(current, 'no models'))
          return
        }
        setPicker({ page: 'enabled', models: list.models })
      })
      .catch((err: unknown) => {
        if (gen !== openGen.current) return
        const message = err instanceof ClientError ? err.message : 'model list failed'
        setSession((current) => failTurn(current, message))
      })
      .finally(() => {
        listing.current = false
      })
  }

  function openReasoning(): void {
    if (busyRef.current) return
    setPicker({ page: 'reasoning' })
  }

  function toggleModel(id: string): void {
    const catalog = pickerRef.current?.page === 'enabled' ? pickerRef.current.models : []
    const next = toggleEnabled(catalog, enabledRef.current, id)
    enabledRef.current = next
    setEnabled(next)
    try {
      writeEnabledModels(next)
    } catch {
      setSession((current) => failTurn(current, 'enabled models not saved'))
    }
  }

  function answerPendingQuestion(answer: Parameters<typeof answerQuestion>[3]): void {
    const current = questionRef.current
    if (!current || answeringQuestion.current === current.requestId) return
    const id = conversationIdRef.current
    answeringQuestion.current = current.requestId
    void answerQuestion(url, id, current.requestId, answer, current.agentId)
      .then((ack) => {
        if (ack.accepted) {
          const answered = answeredQuestionsRef.current.get(id) ?? new Set()
          answered.add(current.requestId)
          answeredQuestionsRef.current.set(id, answered)
          if (conversationIdRef.current === id) {
            setQuestion((visible) => (visible?.requestId === current.requestId ? null : visible))
          }
          return
        }
        updateConversation(id, (session) =>
          failTurn(session, plain(ack.error || 'answer rejected')),
        )
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'answer rejected'
        updateConversation(id, (session) => failTurn(session, message))
      })
      .finally(() => {
        answeringQuestion.current = null
      })
  }

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.ctrl && key.name === 'c') {
      if (busyRef.current) cancelRef.current?.()
      onQuit()
      return
    }
    if (key.ctrl && key.name === '.') {
      if (
        conversationPicker ||
        clearPrompt ||
        clearing ||
        branch !== null ||
        tree !== null ||
        pendingBranch !== null ||
        branching ||
        question !== null
      )
        return
      key.preventDefault()
      slash.hold()
      mention.hold()
      if (conversationPicker) setConversationPicker(false)
      else if (pickerRef.current) closePicker()
      else openCommands()
      return
    }
    if (
      pickerRef.current ||
      conversationPicker ||
      clearPrompt ||
      clearing ||
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null ||
      slash.openRef.current ||
      mention.openRef.current
    )
      return
    if (busyRef.current && isTurnCancelKey(key.name)) {
      key.preventDefault()
      cancelRef.current?.()
      return
    }
    if (key.ctrl && key.name === 'a') {
      const agent = session.agents.find(
        (item) =>
          item.state !== SubAgentState.COMPLETED &&
          item.state !== SubAgentState.FAILED &&
          item.state !== SubAgentState.CANCELLED &&
          item.state !== SubAgentState.INTERRUPTED,
      )
      if (agent) {
        key.preventDefault()
        void cancelAgent(url, conversationIdRef.current, agent.id)
      }
      return
    }
    if (key.ctrl && key.name === 'r') {
      const agent = session.agents.find(
        (item) =>
          item.state === SubAgentState.INTERRUPTED ||
          item.state === SubAgentState.FAILED ||
          item.state === SubAgentState.CANCELLED,
      )
      if (agent) {
        key.preventDefault()
        void resumeAgent(
          url,
          conversationIdRef.current,
          agent.id,
          'Continue the previous task from the durable child transcript.',
        )
      }
      return
    }
    if (key.name === 'tab' && !key.ctrl && !key.shift) {
      key.preventDefault()
      openModels(false)
    }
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
    if (busyRef.current) {
      if (cancellingRef.current) {
        setSession((current) =>
          localNotice(current, 'wait — the previous turn is still cancelling'),
        )
        return
      }
      const id = conversationIdRef.current
      const send = mode === 'steer' ? steerPrompt : queuePrompt
      void send(url, id, text, images)
        .then((ack) => {
          if (!ack.accepted) {
            setSession((current) => failTurn(current, plain(ack.error || 'prompt rejected')))
          } else {
            if (mode === 'queue') setPendingCount((count) => count + 1)
            setSession((current) =>
              localNotice(current, mode === 'steer' ? 'steering prompt accepted' : 'prompt queued'),
            )
          }
        })
        .catch(() => {
          setSession((current) => failTurn(current, 'prompt could not be queued'))
        })
      return
    }
    const problem = promptProblem(text)
    if (problem) {
      setSession((current) => failTurn(current, problem))
      return
    }
    setBranchDraft(null)
    busyRef.current = true
    void runTurn(imageDisplayText(text, images), text, conversationIdRef.current, undefined, images)
  }

  async function runTurn(
    display: string,
    submitted = display,
    id = conversationIdRef.current,
    resumeCommand?: string,
    images: readonly ImageAttachment[] = [],
  ): Promise<void> {
    if (!id || runnersRef.current.has(id)) return
    const stop = new AbortController()
    runnersRef.current.set(id, stop)
    if (!resumeCommand) {
      answeredQuestionsRef.current.set(id, new Set())
      questionsRef.current.delete(id)
    }
    if (resumeCommand) {
      const snapshot = snapshotsRef.current.get(id)
      updateConversation(id, (current) => {
        const restored = snapshot?.transcript
          ? sessionFromSnapshot(snapshot.transcript, snapshot.subAgents)
          : current
        return { ...restored, busy: true, commandId: resumeCommand }
      })
    } else {
      updateConversation(id, (current) => beginTurn(current, display))
    }
    let forceCancelTimer: ReturnType<typeof setTimeout> | null = null
    const ownsRunner = (): boolean => runnersRef.current.get(id) === stop
    const failOwned = (message: string): void => {
      if (!ownsRunner()) return
      updateConversation(id, (current) => (current.busy ? failTurn(current, message) : current))
    }
    if (id === conversationIdRef.current) {
      busyRef.current = true
      cancellingRef.current = false
      setQuestion(null)
      // Ask the server to cancel, but keep reading events until it finishes.
      // Aborting the stream immediately left the server busy and the next
      // submit failed with "turn in progress" / a stray "turn cancelled".
      cancelRef.current = () => {
        cancellingRef.current = true
        void cancel(url, id).catch(() => undefined)
        if (forceCancelTimer === null) {
          forceCancelTimer = setTimeout(() => stop.abort(), CANCEL_GRACE_MS)
        }
      }
    }
    let stream: EventStream | null = null
    const cachedSnapshot = snapshotsRef.current.get(id)
    const cachedSettings = cachedSnapshot ? snapshotSettings(cachedSnapshot) : null
    const requestedModel =
      id === conversationIdRef.current
        ? modelRef.current
        : (cachedSettings?.model ?? serverDefaultsRef.current.model)
    const requestedThinking =
      id === conversationIdRef.current
        ? thinkingRef.current
        : (cachedSettings?.thinking ?? serverDefaultsRef.current.thinking)
    try {
      const server = await fetchInfo(url, stop.signal)
      setLink('connected')
      serverDefaultsRef.current = {
        model: server.model,
        thinking: server.thinking.trim() || 'none',
      }
      if (!resumeCommand) {
        const saved = readSelection()
        const model = keptModel(
          requestedModel,
          id === conversationIdRef.current ? saved?.model : undefined,
          server.model,
        )
        const level =
          requestedThinking ||
          (id === conversationIdRef.current ? saved?.thinking : undefined) ||
          server.thinking ||
          'none'
        const send = choiceToSend(
          { model, thinking: level },
          { model: server.model, thinking: server.thinking },
        )
        if (send.model) {
          const ack = await setModel(url, id, send.model, stop.signal)
          if (!ack.accepted) {
            failOwned(plain(ack.error || 'model rejected'))
            return
          }
          if (id === conversationIdRef.current) {
            modelRef.current = send.model
            setModelName(send.model)
          }
        }
        if (send.thinking) {
          const ack = await setThinking(url, id, send.thinking, stop.signal)
          if (!ack.accepted) {
            failOwned(plain(ack.error || 'thinking rejected'))
            return
          }
          if (id === conversationIdRef.current) {
            thinkingRef.current = send.thinking
            setThinkingName(send.thinking)
          }
        }
      }
      const snapshot = snapshotsRef.current.get(id)
      let after = snapshot?.lastEventSeq ?? 0n
      stream = await EventStream.open(url, id, after, stop.signal)
      let commandId = resumeCommand
      if (!resumeCommand) {
        const ack = await submitWhenIdle(url, id, submitted, images, stop.signal)
        if (!ack.accepted) {
          const reason = ack.error.trim() || 'rejected'
          warn('submit rejected', { commandId: ack.commandId, error: reason })
          failOwned(reason)
          return
        }
        commandId = ack.commandId
        info('submit', { commandId: ack.commandId })
        updateConversation(id, (current) => noteCommand(current, ack.commandId))
      }
      if (!commandId) return
      let finished = false
      while (!stop.signal.aborted) {
        let batch: Awaited<ReturnType<EventStream['nextBatch']>>
        try {
          batch = await stream.nextBatch()
        } catch (err) {
          if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
          await stream.close()
          setLink('offline')
          stream = await reconnectEventStream(url, id, after, stop.signal)
          setLink('connected')
          continue
        }
        if (batch === null) {
          await stream.close()
          setLink('offline')
          stream = await reconnectEventStream(url, id, after, stop.signal)
          setLink('connected')
          continue
        }
        let resync = false
        for (const envelope of batch) {
          if (envelope.eventSeq > after) after = envelope.eventSeq
          const event = envelope.event?.event
          if (event?.case === 'promptStarted' || event?.case === 'promptCancelled') {
            setPendingCount((count) => Math.max(0, count - 1))
          }
          if (envelope.event?.event?.case === 'error') {
            const message = envelope.event.event.value.message
            if (message === 'event log gap' || message === 'event stream lagged') {
              await loadSnapshot(id)
              after = snapshotsRef.current.get(id)?.lastEventSeq ?? after
              resync = true
              break
            }
          }
          if (envelope.event?.event?.case === 'sessionChanged') {
            await loadSnapshot(id)
            continue
          }
          const view = viewEvent(envelope, commandId)
          if (view.kind === 'ignore') continue
          if (view.kind === 'delta' || view.kind === 'reasoning') {
            debug('event', { kind: view.kind, commandId })
          } else info('event', { kind: view.kind, commandId })
          if (view.kind === 'question') {
            const answered = answeredQuestionsRef.current.get(id) ?? new Set()
            if (!answered.has(view.question.requestId)) {
              questionsRef.current.set(id, view.question)
              if (id === conversationIdRef.current) setQuestion(view.question)
            }
            continue
          }
          updateConversation(id, (current) => applyView(current, view).session)
          if (view.kind === 'assistant' || view.kind === 'error') {
            finished = true
            break
          }
          if (view.kind === 'delta' || view.kind === 'reasoning' || view.kind === 'tool') {
            await paint()
            if (stop.signal.aborted) break
          }
        }
        if (resync) {
          await stream.close()
          setLink('offline')
          stream = await reconnectEventStream(url, id, after, stop.signal)
          setLink('connected')
          continue
        }
        if (finished) return
      }
      if (!finished) {
        failOwned(stop.signal.aborted ? 'turn cancelled' : 'server unavailable')
      }
    } catch (err) {
      if (isAbort(err)) {
        failOwned('turn cancelled')
        return
      }
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      if (message === 'server unavailable') setLink('offline')
      warn('request failed', { error: message })
      failOwned(message)
    } finally {
      if (forceCancelTimer !== null) clearTimeout(forceCancelTimer)
      const mine = ownsRunner()
      if (mine) runnersRef.current.delete(id)
      questionsRef.current.delete(id)
      answeredQuestionsRef.current.delete(id)
      if (mine && id === conversationIdRef.current) {
        busyRef.current = false
        cancellingRef.current = false
        cancelRef.current = null
        setQuestion(null)
        answeringQuestion.current = null
        if (pendingReload.current) {
          pendingReload.current = false
          try {
            await loadSnapshot(id)
          } catch {
            // Keep the lines from this turn.
          }
        }
        // A queued prompt may have started on the server after this turn ended.
        try {
          await loadSnapshot(id)
          const snap = snapshotsRef.current.get(id)
          if (
            snap &&
            snap.turnState !== ConversationTurnState.IDLE &&
            snap.activeCommandId &&
            !runnersRef.current.has(id)
          ) {
            void runTurn('', '', id, snap.activeCommandId)
          }
        } catch {
          // Keep the idle UI; the next submit retries if the server is busy.
        }
      }
      await stream?.close()
      await refreshConversations().catch(() => undefined)
    }
  }

  const last = session.lines.at(-1)
  const empty = session.lines.length === 0
  const placeholder = session.busy && last?.role === 'user'
  const streaming = session.busy && (session.sawDelta || last?.role === 'reasoning')
  const visibleOverlay = activeOverlay({
    question: question !== null,
    clear: clearPrompt || clearing,
    branching,
    'branch-summary': pendingBranch !== null,
    branch: branch !== null,
    tree: tree !== null,
    conversations: conversationPicker,
    plugins: pluginConfig !== null,
    models: picker !== null,
  })
  return (
    <box
      style={{
        backgroundColor: theme.canvas,
        flexDirection: 'column',
        height: '100%',
        width: '100%',
      }}
    >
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
      {visibleOverlay === 'models' && picker ? (
        <ModelPicker
          current={modelName}
          enabled={enabled}
          thinking={thinking}
          models={picker.page === 'models' || picker.page === 'enabled' ? picker.models : []}
          page={picker.page}
          canBack={picker.page === 'models' && picker.fromCommands}
          onBack={() => setPicker({ page: 'commands' })}
          onClose={closePicker}
          onOpenEnabled={openEnabled}
          onOpenModels={() => openModels(true)}
          onOpenPluginSettings={() => openPluginSettings()}
          onOpenToolApprovals={() => openPluginSettings('core')}
          onOpenReasoning={openReasoning}
          onOpenConversations={() => {
            closePicker()
            void openConversationPicker()
          }}
          onSelect={choose}
          onSelectReasoning={(level) => {
            closePicker()
            applyThinking(level)
          }}
          onToggleEnabled={toggleModel}
        />
      ) : null}
      {visibleOverlay === 'plugins' && pluginConfig ? (
        <PluginSettings
          view={pluginConfig.view}
          models={pluginConfig.models}
          schedules={pluginConfig.schedules}
          initialPage={pluginConfig.initialPage}
          onClose={() => setPluginConfig(null)}
          onSave={savePluginSetting}
          onSaveSkipApprovals={saveSkipApprovals}
          onSaveShellHost={saveShellHost}
          onScheduleAction={changeSchedule}
        />
      ) : null}
      {visibleOverlay === 'conversations' && conversationPicker ? (
        <ConversationPicker
          summaries={summaries}
          currentId={conversationId}
          runningIds={new Set(runnersRef.current.keys())}
          onClose={() => setConversationPicker(false)}
          onSelect={(id) => {
            void selectConversation(id).catch((err) => {
              const message = err instanceof ClientError ? err.message : 'conversation unavailable'
              setConversationPicker(false)
              setSession((current) => failTurn(current, message))
            })
          }}
        />
      ) : null}
      {visibleOverlay === 'branch' && branch ? (
        <BranchPicker
          title="Branch"
          choices={branch}
          onClose={() => setBranch(null)}
          onSelect={(choice) => {
            chooseBranch(choice)
          }}
        />
      ) : null}
      {visibleOverlay === 'tree' && tree ? (
        <BranchPicker
          title="Conversation tree"
          choices={tree}
          onClose={() => setTree(null)}
          onSelect={(choice) => {
            chooseTree(choice)
          }}
        />
      ) : null}
      {visibleOverlay === 'branch-summary' && pendingBranch ? (
        <BranchSummaryPicker
          onClose={() => setPendingBranch(null)}
          onSelect={(summarize) => {
            void applyBranch(summarize)
          }}
        />
      ) : null}
      {visibleOverlay === 'branching' ? <BranchingModal summarize={summarizingBranch} /> : null}
      {visibleOverlay === 'clear' ? (
        <ClearConversationsPrompt
          clearing={clearing}
          onCancel={() => setClearPrompt(false)}
          onConfirm={() => {
            void runClearConversations()
          }}
        />
      ) : null}
      {visibleOverlay === 'question' && question ? (
        question.kind === 'approval' ? (
          <ApprovalPrompt
            key={question.requestId}
            question={question}
            onAnswer={answerPendingQuestion}
            onCancel={() => answerPendingQuestion({ case: 'cancelled', value: true })}
          />
        ) : (
          <QuestionPrompt
            key={question.requestId}
            question={question}
            onAnswer={answerPendingQuestion}
            onCancel={() => answerPendingQuestion({ case: 'cancelled', value: true })}
          />
        )
      ) : null}
      <Composer
        busy={session.busy}
        blocked={
          picker !== null ||
          pluginConfig !== null ||
          conversationPicker ||
          clearPrompt ||
          clearing ||
          branch !== null ||
          tree !== null ||
          pendingBranch !== null ||
          branching ||
          question !== null
        }
        model={modelName}
        thinking={thinking}
        agentStatus={subAgentLabel(session.agents)}
        status={link}
        usage={session.usage}
        prefill={branchDraft?.text}
        prefillImages={branchDraft?.images}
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
        onNotice={(text) => setSession((current) => localNotice(current, text))}
      />
      {pendingCount > 0 ? (
        <text
          fg={theme.textFaint}
        >{`${pendingCount} pending prompt${pendingCount === 1 ? '' : 's'}`}</text>
      ) : null}
      {debugEnabled() ? <Fps /> : null}
    </box>
  )
}
