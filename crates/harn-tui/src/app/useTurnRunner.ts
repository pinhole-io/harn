import { type Dispatch, type RefObject, type SetStateAction, useEffect, useRef } from 'react'

import { type ImageAttachment, imageDisplayText } from '../features/attachments'
import {
  applyView,
  beginTurn,
  failTurn,
  localNotice,
  noteCommand,
  plain,
  promptProblem,
  sessionFromSnapshot,
  viewEvent,
} from '../features/chat'
import type { QuestionAnswer } from '../features/questions/types'
import { ConversationTurnState, ErrorCode, SubAgentState } from '../gen/harn_pb'
import { debug, info, warn } from '../platform/log'
import {
  answerQuestion,
  ClientError,
  cancel,
  cancelAgent,
  EventStream,
  fetchInfo,
  invokeSkill,
  isAbort,
  openEventStreamWithRetry,
  queuePrompt,
  resumeAgent,
  setModel,
  setThinking,
  steerPrompt,
  submit,
} from '../transport'
import type { ConversationRuntimeController } from './useConversationRuntime'
import type { ModelSelectionController } from './useModelSelection'

type TurnRuntime = Pick<
  ConversationRuntimeController,
  | 'cachedSnapshot'
  | 'clearStoredQuestion'
  | 'conversationIdRef'
  | 'hideAnsweredQuestion'
  | 'hideSelectedQuestion'
  | 'loadSnapshot'
  | 'questionRef'
  | 'refreshConversations'
  | 'reloadAfterTurn'
  | 'session'
  | 'setPendingCount'
  | 'setSession'
  | 'storeQuestion'
  | 'updateConversation'
>

type TurnModels = Pick<
  ModelSelectionController,
  'acceptTurnModel' | 'acceptTurnThinking' | 'selectionForTurn' | 'setServerDefaults' | 'turnChoice'
>

export type TurnRunnerController = {
  busyRef: RefObject<boolean>
  isRunning: (id: string) => boolean
  runningIds: () => ReadonlySet<string>
  onConversationSelected: (id: string) => void
  resumeTurn: (id: string, commandId: string) => void
  resetQuestionTracking: () => void
  startSkillTurn: (display: string, id: string, args: string) => void
  submitPrompt: (
    text: string,
    images: ImageAttachment[],
    mode: 'submit' | 'queue' | 'steer',
  ) => void
  answerPendingQuestion: (answer: QuestionAnswer) => void
  cancelSelectedTurn: () => void
  cancelActiveSubAgent: () => boolean
  resumeInterruptedSubAgent: () => boolean
}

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
/** Clean end-of-stream replies before the turn stops reconnecting. */
const MAX_CLEAN_EOF = 8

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

export function useTurnRunner({
  url,
  runtime,
  models,
  setLink,
  clearBranchDraft,
}: {
  url: string
  runtime: TurnRuntime
  models: TurnModels
  setLink: Dispatch<SetStateAction<'connected' | 'offline'>>
  clearBranchDraft: () => void
}): TurnRunnerController {
  const busyRef = useRef(false)
  const cancellingIds = useRef(new Set<string>())
  const cancelHandlers = useRef(new Map<string, () => void>())
  const runnersRef = useRef(new Map<string, AbortController>())
  const answeredQuestionsRef = useRef(new Map<string, Set<string>>())
  const answeringQuestion = useRef<string | null>(null)
  const clearBranchDraftRef = useRef(clearBranchDraft)
  clearBranchDraftRef.current = clearBranchDraft

  useEffect(() => {
    if (runtime.session.busy) answeringQuestion.current = null
  }, [runtime.session.busy])

  useEffect(() => {
    return () => {
      for (const runner of runnersRef.current.values()) runner.abort()
      runnersRef.current.clear()
    }
  }, [url])

  function cancelSelectedTurn(): void {
    cancelHandlers.current.get(runtime.conversationIdRef.current)?.()
  }

  function answerPendingQuestion(answer: QuestionAnswer): void {
    const current = runtime.questionRef.current
    if (!current || answeringQuestion.current === current.requestId) return
    const id = runtime.conversationIdRef.current
    answeringQuestion.current = current.requestId
    void answerQuestion(url, id, current.requestId, answer, current.agentId)
      .then((ack) => {
        if (ack.accepted) {
          const answered = answeredQuestionsRef.current.get(id) ?? new Set()
          answered.add(current.requestId)
          answeredQuestionsRef.current.set(id, answered)
          runtime.hideAnsweredQuestion(id, current.requestId)
          return
        }
        runtime.updateConversation(id, (session) =>
          sideError(session, plain(ack.error || 'answer rejected')),
        )
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'answer rejected'
        runtime.updateConversation(id, (session) => sideError(session, message))
      })
      .finally(() => {
        answeringQuestion.current = null
      })
  }

  function releaseStuckBusy(id: string): void {
    if (busyRef.current && !runnersRef.current.has(id)) busyRef.current = false
  }

  function sideError(session: Parameters<typeof failTurn>[0], message: string) {
    return session.busy ? localNotice(session, message) : failTurn(session, message)
  }

  function submitPrompt(
    text: string,
    images: ImageAttachment[],
    mode: 'submit' | 'queue' | 'steer',
  ): void {
    const id = runtime.conversationIdRef.current
    releaseStuckBusy(id)
    if (busyRef.current) {
      if (cancellingIds.current.has(id)) {
        runtime.setSession((current) =>
          localNotice(current, 'wait — the previous turn is still cancelling'),
        )
        return
      }
      const send = mode === 'steer' ? steerPrompt : queuePrompt
      void send(url, id, text, images)
        .then((ack) => {
          if (!ack.accepted) {
            runtime.setSession((current) =>
              sideError(current, plain(ack.error || 'prompt rejected')),
            )
          } else {
            if (mode === 'queue') runtime.setPendingCount((count) => count + 1)
            runtime.setSession((current) =>
              localNotice(current, mode === 'steer' ? 'steering prompt accepted' : 'prompt queued'),
            )
          }
        })
        .catch(() => {
          runtime.setSession((current) => sideError(current, 'prompt could not be queued'))
        })
      return
    }
    const problem = promptProblem(text)
    if (problem) {
      runtime.setSession((current) => failTurn(current, problem))
      return
    }
    clearBranchDraftRef.current()
    void runTurn(imageDisplayText(text, images), text, id, undefined, images)
  }

  function startSkillTurn(display: string, skillId: string, args: string): void {
    const id = runtime.conversationIdRef.current
    releaseStuckBusy(id)
    if (busyRef.current) return
    void runTurn(display, display, id, undefined, [], {
      id: skillId,
      args,
    })
  }

  async function runTurn(
    display: string,
    submitted = display,
    id = runtime.conversationIdRef.current,
    resumeCommand?: string,
    images: readonly ImageAttachment[] = [],
    skill?: { id: string; args: string },
  ): Promise<void> {
    if (runnersRef.current.has(id)) return
    if (!id && runtime.conversationIdRef.current === id) busyRef.current = false
    const stop = new AbortController()
    runnersRef.current.set(id, stop)
    if (!resumeCommand) {
      answeredQuestionsRef.current.set(id, new Set())
      runtime.clearStoredQuestion(id)
    }
    if (resumeCommand) {
      const snapshot = runtime.cachedSnapshot(id)
      runtime.updateConversation(id, (current) => {
        const restored = snapshot?.transcript
          ? sessionFromSnapshot(snapshot.transcript, snapshot.subAgents)
          : current
        return { ...restored, busy: true, commandId: resumeCommand }
      })
    } else {
      runtime.updateConversation(id, (current) => beginTurn(current, display))
    }
    let forceCancelTimer: ReturnType<typeof setTimeout> | null = null
    const ownsRunner = (): boolean => runnersRef.current.get(id) === stop
    const failOwned = (message: string): void => {
      if (!ownsRunner()) return
      runtime.updateConversation(id, (current) =>
        current.busy ? failTurn(current, message) : current,
      )
    }
    if (id === runtime.conversationIdRef.current) {
      busyRef.current = true
      cancellingIds.current.delete(id)
      runtime.hideSelectedQuestion()
    }
    cancelHandlers.current.set(id, () => {
      cancellingIds.current.add(id)
      void cancel(url, id).catch(() => undefined)
      if (forceCancelTimer === null) {
        forceCancelTimer = setTimeout(() => stop.abort(), CANCEL_GRACE_MS)
      }
    })
    let stream: EventStream | null = null
    const cachedSnapshot = runtime.cachedSnapshot(id)
    const requested = models.selectionForTurn(
      id === runtime.conversationIdRef.current,
      cachedSnapshot,
    )
    try {
      const server = await fetchInfo(url, stop.signal)
      setLink('connected')
      models.setServerDefaults(server)
      if (!resumeCommand) {
        const send = models.turnChoice(server, requested, id === runtime.conversationIdRef.current)
        if (send.model) {
          const ack = await setModel(url, id, send.model, stop.signal)
          if (!ack.accepted) {
            failOwned(plain(ack.error || 'model rejected'))
            return
          }
          if (id === runtime.conversationIdRef.current) models.acceptTurnModel(send.model)
        }
        if (send.thinking) {
          const ack = await setThinking(url, id, send.thinking, stop.signal)
          if (!ack.accepted) {
            failOwned(plain(ack.error || 'thinking rejected'))
            return
          }
          if (id === runtime.conversationIdRef.current) {
            models.acceptTurnThinking(send.thinking)
          }
        }
      }
      const snapshot = runtime.cachedSnapshot(id)
      let after = snapshot?.lastEventSeq ?? 0n
      stream = await EventStream.open(url, id, after, stop.signal)
      let commandId = resumeCommand
      if (!resumeCommand) {
        const ack = skill
          ? await invokeSkill(url, id, skill.id, skill.args, stop.signal)
          : await submitWhenIdle(url, id, submitted, images, stop.signal)
        if (!ack.accepted) {
          const reason = ack.error.trim() || 'rejected'
          warn('submit rejected', {
            conversationId: id,
            commandId: ack.commandId,
            error: reason,
          })
          failOwned(reason)
          return
        }
        commandId = ack.commandId
        info('submit', { conversationId: id, commandId: ack.commandId })
        runtime.updateConversation(id, (current) => noteCommand(current, ack.commandId))
      }
      if (!commandId) return
      let finished = false
      let cleanEof = 0
      while (!stop.signal.aborted) {
        let batch: Awaited<ReturnType<EventStream['nextBatch']>>
        try {
          batch = await stream.nextBatch()
        } catch (err) {
          if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
          await stream.close()
          stream = await reconnectEventStream(url, id, after, stop.signal)
          continue
        }
        if (batch === null) {
          cleanEof += 1
          if (cleanEof > MAX_CLEAN_EOF) {
            failOwned('server unavailable')
            return
          }
          await stream.close()
          stream = await reconnectEventStream(url, id, after, stop.signal)
          continue
        }
        cleanEof = 0
        let resync = false
        let paintChunk = false
        for (const envelope of batch) {
          if (envelope.eventSeq > after) after = envelope.eventSeq
          const event = envelope.event?.event
          if (event?.case === 'promptStarted' || event?.case === 'promptCancelled') {
            runtime.setPendingCount((count) => Math.max(0, count - 1))
          }
          if (event?.case === 'error') {
            const gap =
              event.value.code === ErrorCode.EVENT_GAP ||
              event.value.code === ErrorCode.EVENT_LAGGED
            if (!gap && event.value.commandId !== commandId) continue
            if (gap) {
              await runtime.loadSnapshot(id)
              after = runtime.cachedSnapshot(id)?.lastEventSeq ?? after
              resync = true
              break
            }
          }
          if (event?.case === 'sessionChanged') {
            await runtime.loadSnapshot(id)
            continue
          }
          const view = viewEvent(envelope, commandId)
          if (view.kind === 'ignore') continue
          if (view.kind === 'delta' || view.kind === 'reasoning') {
            debug('event', { kind: view.kind, conversationId: id, commandId })
          } else info('event', { kind: view.kind, conversationId: id, commandId })
          if (view.kind === 'question') {
            const pending = runtime
              .cachedSnapshot(id)
              ?.pendingInputs.some((item) => item.requestId === view.question.requestId)
            const answered = answeredQuestionsRef.current.get(id) ?? new Set()
            if (pending || !answered.has(view.question.requestId)) {
              runtime.storeQuestion(id, view.question)
            }
            continue
          }
          runtime.updateConversation(id, (current) => applyView(current, view).session)
          if (view.kind === 'assistant' || view.kind === 'error') {
            finished = true
            break
          }
          if (view.kind === 'delta' || view.kind === 'reasoning' || view.kind === 'tool') {
            paintChunk = true
          }
        }
        if (paintChunk) await paint()
        if (stop.signal.aborted) break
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
      cancelHandlers.current.delete(id)
      if (mine) cancellingIds.current.delete(id)
      if (mine && id === runtime.conversationIdRef.current) {
        busyRef.current = false
        answeringQuestion.current = null
        await runtime.reloadAfterTurn(id)
        try {
          await runtime.loadSnapshot(id)
          const snap = runtime.cachedSnapshot(id)
          const waiting =
            snap?.turnState === ConversationTurnState.WAITING_FOR_INPUT &&
            snap.pendingInputs.length > 0
          if (!waiting) {
            runtime.clearStoredQuestion(id)
            answeredQuestionsRef.current.delete(id)
          }
          if (
            snap &&
            snap.turnState !== ConversationTurnState.IDLE &&
            snap.activeCommandId &&
            !runnersRef.current.has(id)
          ) {
            void runTurn('', '', id, snap.activeCommandId)
          }
        } catch {
          // Keep the question on screen. The next snapshot replaces it.
        }
      } else if (mine) {
        runtime.clearStoredQuestion(id)
        answeredQuestionsRef.current.delete(id)
      }
      await stream?.close()
      await runtime.refreshConversations().catch(() => undefined)
    }
  }

  function cancelActiveSubAgent(): boolean {
    const agent = runtime.session.agents.find(
      (item) =>
        item.state !== SubAgentState.COMPLETED &&
        item.state !== SubAgentState.FAILED &&
        item.state !== SubAgentState.CANCELLED &&
        item.state !== SubAgentState.INTERRUPTED,
    )
    if (agent) {
      void cancelAgent(url, runtime.conversationIdRef.current, agent.id)
      return true
    }
    return false
  }

  function resumeInterruptedSubAgent(): boolean {
    const agent = runtime.session.agents.find(
      (item) =>
        item.state === SubAgentState.INTERRUPTED ||
        item.state === SubAgentState.FAILED ||
        item.state === SubAgentState.CANCELLED,
    )
    if (agent) {
      void resumeAgent(
        url,
        runtime.conversationIdRef.current,
        agent.id,
        'Continue the previous task from the durable child transcript.',
      )
      return true
    }
    return false
  }

  return {
    busyRef,
    isRunning: (id) => runnersRef.current.has(id),
    runningIds: () => new Set(runnersRef.current.keys()),
    onConversationSelected: (id) => {
      busyRef.current = runnersRef.current.has(id)
    },
    resumeTurn: (id, commandId) => {
      void runTurn('', '', id, commandId)
    },
    resetQuestionTracking: () => {
      answeredQuestionsRef.current.clear()
    },
    startSkillTurn,
    submitPrompt,
    answerPendingQuestion,
    cancelSelectedTurn,
    cancelActiveSubAgent,
    resumeInterruptedSubAgent,
  }
}
