import { useKeyboard, useRenderer } from '@opentui/react'
import { useEffect, useRef, useState } from 'react'
import { BranchingModal } from './BranchingModal'
import { BranchPicker } from './BranchPicker'
import { BranchSummaryPicker } from './BranchSummaryPicker'
import { Composer } from './Composer'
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
} from './chat'
import {
  answerQuestion,
  branchSession,
  ClientError,
  cancel,
  compactSession,
  EventStream,
  fetchInfo,
  fetchSession,
  forkSession,
  isAbort,
  listModels,
  newSession,
  setModel,
  setThinking,
  submit,
} from './client'
import { readEnabledModels, writeEnabledModels } from './enabledModels'
import { EMPTY_PROMPT, fpsLabel } from './labels'
import { debug, debugEnabled, info, warn } from './log'
import { ModelPicker } from './ModelPicker'
import { availableModels, toggleEnabled } from './models'
import { QuestionPrompt } from './QuestionPrompt'
import { reasoningForModel } from './reasoning'
import { SlashPanel } from './SlashPanel'
import { choiceToSend, keptModel, readSelection, writeSelection } from './selection'
import { Transcript } from './Transcript'
import { theme } from './theme'
import { useMention } from './useMention'
import { useSlash } from './useSlash'

function paint(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0)
  })
}

function reconnectDelay(signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    const timer = setTimeout(done, 250)
    signal.addEventListener('abort', done, { once: true })

    function done(): void {
      clearTimeout(timer)
      signal.removeEventListener('abort', done)
      resolve()
    }
  })
}

async function reconnectEventStream(
  baseUrl: string,
  after: bigint,
  signal: AbortSignal,
): Promise<EventStream> {
  while (!signal.aborted) {
    try {
      return await EventStream.open(baseUrl, after, signal)
    } catch (err) {
      if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
      await reconnectDelay(signal)
    }
  }
  throw new DOMException('aborted', 'AbortError')
}

const FPS_POLL_MS = 1000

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

export function App({ url, onQuit }: { url: string; onQuit: () => void }) {
  const [session, setSession] = useState<Session>(emptySession)
  const [link, setLink] = useState<'connected' | 'offline'>('offline')
  const [sessionsEnabled, setSessionsEnabled] = useState(false)
  const [modelName, setModelName] = useState('')
  const [thinking, setThinkingName] = useState('none')
  const [enabled, setEnabled] = useState<string[] | null>(() => readEnabledModels())
  const [picker, setPicker] = useState<
    | { page: 'commands' }
    | { page: 'models'; models: string[]; fromCommands: boolean }
    | { page: 'enabled'; models: string[] }
    | { page: 'reasoning' }
    | null
  >(null)
  const sessionRef = useRef(session)
  sessionRef.current = session
  const busyRef = useRef(false)
  const turnRef = useRef(0)
  const cancelRef = useRef<(() => void) | null>(null)
  const pickerRef = useRef(picker)
  pickerRef.current = picker
  const enabledRef = useRef(enabled)
  enabledRef.current = enabled
  const thinkingRef = useRef(thinking)
  thinkingRef.current = thinking
  const modelRef = useRef(modelName)
  modelRef.current = modelName
  const picked = useRef(false)
  const listing = useRef(false)
  const openGen = useRef(0)
  const [workspace, setWorkspace] = useState('')
  const [branch, setBranch] = useState<BranchChoice[] | null>(null)
  const [tree, setTree] = useState<BranchChoice[] | null>(null)
  const [pendingBranch, setPendingBranch] = useState<BranchChoice | null>(null)
  const [branching, setBranching] = useState(false)
  const [summarizingBranch, setSummarizingBranch] = useState(false)
  const [branchDraft, setBranchDraft] = useState<string | null>(null)
  const [question, setQuestion] = useState<InputQuestion | null>(null)
  const snapshotRef = useRef<Awaited<ReturnType<typeof fetchSession>> | null>(null)
  const sessionsEnabledRef = useRef(false)
  sessionsEnabledRef.current = sessionsEnabled
  const pendingReload = useRef(false)
  const questionRef = useRef<InputQuestion | null>(null)
  questionRef.current = question
  const answeredQuestions = useRef(new Set<string>())
  const answeringQuestion = useRef<string | null>(null)
  const slash = useSlash({
    busy: session.busy,
    pickerOpen:
      picker !== null ||
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null,
    sessionsEnabled,
    onHelp: (text) => setSession((current) => localNotice(current, text)),
    onConfig: openCommands,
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
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null ||
      slash.open,
    workspace,
  )

  async function loadSnapshot(): Promise<void> {
    if (!sessionsEnabledRef.current) return
    const snapshot = await fetchSession(url)
    snapshotRef.current = snapshot
    if (busyRef.current) {
      pendingReload.current = true
      return
    }
    setSession(sessionFromSnapshot(snapshot))
  }

  async function runSessionCommand(
    kind: 'new' | 'compact' | 'fork',
    instructions = '',
  ): Promise<void> {
    if (busyRef.current || !sessionsEnabledRef.current) return
    try {
      const ack =
        kind === 'new'
          ? await newSession(url)
          : kind === 'compact'
            ? await compactSession(url, instructions)
            : await forkSession(url)
      if (!ack.accepted) {
        setSession((current) => failTurn(current, plain(ack.error || 'rejected')))
        return
      }
      if (kind === 'new') setSession(emptySession())
      await loadSnapshot()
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
      const choices = branchChoices(snapshot)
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
      const choices = treeChoices(snapshot)
      if (choices.length === 0) {
        setSession((current) => localNotice(current, 'No messages in the session tree'))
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
    const selected = snapshotRef.current?.entries.find((entry) => entry.id === choice.id)
    if (!selected) {
      setSession((current) => failTurn(current, 'branch message not found'))
      return
    }
    setBranching(true)
    setSummarizingBranch(summarize)
    try {
      const ack = await branchSession(url, choice.id, summarize)
      if (!ack.accepted) {
        setSession((current) => failTurn(current, plain(ack.error || 'rejected')))
        return
      }
      await loadSnapshot()
      setBranchDraft(selected.body.case === 'user' ? selected.body.value.text : null)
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
        setSessionsEnabled(server.sessionsEnabled)
        sessionsEnabledRef.current = server.sessionsEnabled
        if (server.workspace.trim()) setWorkspace(server.workspace)
        if (server.sessionsEnabled) {
          try {
            await loadSnapshot()
          } catch {
            if (alive) setSession((current) => failTurn(current, 'session not loaded'))
          }
        } else {
          snapshotRef.current = null
          setSession(emptySession())
        }
        if (!alive) return
        if (picked.current) {
          const model = keptModel(modelRef.current, saved?.model, server.model)
          if (model && model !== server.model) {
            const ack = await setModel(url, model)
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
            const ack = await setModel(url, saved.model)
            if (!alive || picked.current) return
            if (ack.accepted) model = saved.model
          }
          const level = reasoningForModel(model, saved?.thinking ?? thinking)
          if (saved && level !== thinking) {
            const ack = await setThinking(url, level)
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
    if (link !== 'connected' || !sessionsEnabled) return
    let alive = true
    const stop = new AbortController()
    let stream: EventStream | null = null
    void (async () => {
      try {
        const server = await fetchInfo(url, stop.signal)
        stream = await EventStream.open(url, server.lastEventSeq, stop.signal)
        while (alive) {
          const batch = await stream.nextBatch()
          if (batch === null || !alive) break
          for (const envelope of batch) {
            if (envelope.event?.event?.case !== 'sessionChanged') continue
            try {
              await loadSnapshot()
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
  }, [link, sessionsEnabled, url])

  useEffect(() => {
    if (!session.busy) return
    openGen.current += 1
    setPicker(null)
    setBranch(null)
    setTree(null)
    setPendingBranch(null)
    setQuestion(null)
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
    void setModel(url, id)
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
          const modelAck = await setModel(url, model)
          if (!modelAck.accepted) {
            setSession((current) => failTurn(current, plain(modelAck.error || 'model rejected')))
            return
          }
          modelRef.current = model
          setModelName(model)
        }
        const ack = await setThinking(url, level)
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
    if (busyRef.current || pickerRef.current) return
    setPicker({ page: 'commands' })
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

  function answerPendingQuestion(answer: Parameters<typeof answerQuestion>[2]): void {
    const current = questionRef.current
    if (!current || answeringQuestion.current === current.requestId) return
    answeringQuestion.current = current.requestId
    void answerQuestion(url, current.requestId, answer)
      .then((ack) => {
        if (ack.accepted) {
          answeredQuestions.current.add(current.requestId)
          setQuestion((visible) => (visible?.requestId === current.requestId ? null : visible))
          return
        }
        setSession((session) => failTurn(session, plain(ack.error || 'answer rejected')))
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'answer rejected'
        setSession((session) => failTurn(session, message))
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
      if (pickerRef.current) closePicker()
      else openCommands()
      return
    }
    if (
      pickerRef.current ||
      branch !== null ||
      tree !== null ||
      pendingBranch !== null ||
      branching ||
      question !== null ||
      slash.openRef.current ||
      mention.openRef.current
    )
      return
    if (key.name === 'tab' && !key.ctrl && !key.shift) {
      key.preventDefault()
      openModels(false)
    }
  })

  function onSubmit(text: string): void {
    if (text === '/quit') {
      onQuit()
      return
    }
    if (slash.consume(text)) return
    if (busyRef.current) return
    const problem = promptProblem(text)
    if (problem) {
      setSession((current) => failTurn(current, problem))
      return
    }
    setBranchDraft(null)
    busyRef.current = true
    void runTurn(text)
  }

  async function runTurn(display: string, submitted = display): Promise<void> {
    const turn = turnRef.current + 1
    turnRef.current = turn
    answeredQuestions.current.clear()
    setQuestion(null)
    setSession((current) => beginTurn(current, display))
    const stop = new AbortController()
    cancelRef.current = () => {
      void cancel(url).catch(() => undefined)
      stop.abort()
    }
    let stream: EventStream | null = null
    try {
      const server = await fetchInfo(url, stop.signal)
      setLink('connected')
      const saved = readSelection()
      const model = keptModel(modelRef.current, saved?.model, server.model)
      const level = thinkingRef.current || saved?.thinking || server.thinking || 'none'
      const send = choiceToSend(
        { model, thinking: level },
        { model: server.model, thinking: server.thinking },
      )
      if (send.model) {
        const ack = await setModel(url, send.model, stop.signal)
        if (turn !== turnRef.current) return
        if (!ack.accepted) {
          setSession((current) => failTurn(current, plain(ack.error || 'model rejected')))
          return
        }
        modelRef.current = send.model
        setModelName(send.model)
      }
      if (send.thinking) {
        const ack = await setThinking(url, send.thinking, stop.signal)
        if (turn !== turnRef.current) return
        if (!ack.accepted) {
          setSession((current) => failTurn(current, plain(ack.error || 'thinking rejected')))
          return
        }
        thinkingRef.current = send.thinking
        setThinkingName(send.thinking)
      }
      stream = await EventStream.open(url, server.lastEventSeq, stop.signal)
      let after = server.lastEventSeq
      const ack = await submit(url, submitted, stop.signal)
      if (turn !== turnRef.current) return
      if (!ack.accepted) {
        const reason = ack.error.trim() || 'rejected'
        warn('submit rejected', { commandId: ack.commandId, error: reason })
        setSession((current) => failTurn(current, reason))
        return
      }
      info('submit', { commandId: ack.commandId })
      setSession((current) => noteCommand(current, ack.commandId))
      let finished = false
      while (!stop.signal.aborted) {
        let batch: Awaited<ReturnType<EventStream['nextBatch']>>
        try {
          batch = await stream.nextBatch()
        } catch (err) {
          if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
          await stream.close()
          stream = await reconnectEventStream(url, after, stop.signal)
          continue
        }
        if (batch === null) {
          await stream.close()
          stream = await reconnectEventStream(url, after, stop.signal)
          continue
        }
        for (const envelope of batch) {
          if (envelope.eventSeq > after) after = envelope.eventSeq
          const view = viewEvent(envelope, ack.commandId)
          if (view.kind === 'ignore') continue
          if (view.kind === 'delta' || view.kind === 'reasoning') {
            debug('event', { kind: view.kind, commandId: ack.commandId })
          } else info('event', { kind: view.kind, commandId: ack.commandId })
          if (view.kind === 'question') {
            if (
              !answeredQuestions.current.has(view.question.requestId) &&
              answeringQuestion.current !== view.question.requestId
            ) {
              setQuestion(view.question)
            }
            continue
          }
          setSession((current) => applyView(current, view).session)
          if (view.kind === 'assistant' || view.kind === 'error') {
            finished = true
            break
          }
          if (view.kind === 'delta' || view.kind === 'reasoning' || view.kind === 'tool') {
            await paint()
            if (turn !== turnRef.current) return
            if (stop.signal.aborted) break
          }
        }
        if (finished) return
      }
      if (!finished) {
        setSession((current) =>
          current.busy
            ? failTurn(current, stop.signal.aborted ? 'turn cancelled' : 'server unavailable')
            : current,
        )
      }
    } catch (err) {
      if (turn !== turnRef.current) return
      if (isAbort(err)) {
        setSession((current) => (current.busy ? failTurn(current, 'turn cancelled') : current))
        return
      }
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      if (message === 'server unavailable') setLink('offline')
      warn('request failed', { error: message })
      setSession((current) => failTurn(current, message))
    } finally {
      if (turn === turnRef.current) {
        busyRef.current = false
        cancelRef.current = null
        setQuestion(null)
        answeredQuestions.current.clear()
        answeringQuestion.current = null
        if (pendingReload.current) {
          pendingReload.current = false
          try {
            await loadSnapshot()
          } catch {
            // Keep the lines from this turn.
          }
        }
      }
      await stream?.close()
    }
  }

  const last = session.lines.at(-1)
  const empty = session.lines.length === 0
  const placeholder = session.busy && last?.role === 'user'
  const streaming = session.busy && (session.sawDelta || last?.role === 'reasoning')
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
      {picker ? (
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
          onOpenReasoning={openReasoning}
          onSelect={choose}
          onSelectReasoning={(level) => {
            closePicker()
            applyThinking(level)
          }}
          onToggleEnabled={toggleModel}
        />
      ) : null}
      {branch ? (
        <BranchPicker
          title="Branch"
          choices={branch}
          onClose={() => setBranch(null)}
          onSelect={(choice) => {
            chooseBranch(choice)
          }}
        />
      ) : null}
      {tree ? (
        <BranchPicker
          title="Session tree"
          choices={tree}
          onClose={() => setTree(null)}
          onSelect={(choice) => {
            chooseTree(choice)
          }}
        />
      ) : null}
      {pendingBranch ? (
        <BranchSummaryPicker
          onClose={() => setPendingBranch(null)}
          onSelect={(summarize) => {
            void applyBranch(summarize)
          }}
        />
      ) : null}
      {branching ? <BranchingModal summarize={summarizingBranch} /> : null}
      {question ? (
        <QuestionPrompt
          key={question.requestId}
          question={question}
          onAnswer={answerPendingQuestion}
          onCancel={() => answerPendingQuestion({ case: 'cancelled', value: true })}
        />
      ) : null}
      <Composer
        busy={session.busy}
        blocked={
          picker !== null ||
          branch !== null ||
          tree !== null ||
          pendingBranch !== null ||
          branching ||
          question !== null
        }
        model={modelName}
        thinking={thinking}
        status={link}
        usage={session.usage}
        prefill={branchDraft}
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
      />
      {debugEnabled() ? <Fps /> : null}
    </box>
  )
}
