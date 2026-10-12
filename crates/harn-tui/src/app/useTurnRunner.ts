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
import { SubAgentState } from '../gen/harn_pb'
import { debug, info, warn } from '../platform/log'
import {
  answerQuestion,
  ClientError,
  cancel,
  cancelAgent,
  EventStream,
  fetchInfo,
  isAbort,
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
  startSkillTurn: (display: string, submitted: string) => void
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
  conversationId: string,
  after: bigint,
  signal: AbortSignal,
): Promise<EventStream> {
  while (!signal.aborted) {
    try {
      return await EventStream.open(baseUrl, conversationId, after, signal)
    } catch (err) {
      if (!(err instanceof ClientError) || err.message !== 'server unavailable') throw err
      await reconnectDelay(signal)
    }
  }
  throw new DOMException('aborted', 'AbortError')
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
    const id = runtime.conversationIdRef.current
    const runner = runnersRef.current.get(id)
    if (!runner) return
    void cancel(url, id).catch(() => undefined)
    runner.abort()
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
          failTurn(session, plain(ack.error || 'answer rejected')),
        )
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'answer rejected'
        runtime.updateConversation(id, (session) => failTurn(session, message))
      })
      .finally(() => {
        answeringQuestion.current = null
      })
  }

  function submitPrompt(
    text: string,
    images: ImageAttachment[],
    mode: 'submit' | 'queue' | 'steer',
  ): void {
    if (busyRef.current) {
      const id = runtime.conversationIdRef.current
      const send = mode === 'steer' ? steerPrompt : queuePrompt
      void send(url, id, text, images)
        .then((ack) => {
          if (!ack.accepted) {
            runtime.setSession((current) =>
              failTurn(current, plain(ack.error || 'prompt rejected')),
            )
          } else {
            if (mode === 'queue') runtime.setPendingCount((count) => count + 1)
            runtime.setSession((current) =>
              localNotice(current, mode === 'steer' ? 'steering prompt accepted' : 'prompt queued'),
            )
          }
        })
        .catch(() => {
          runtime.setSession((current) => failTurn(current, 'prompt could not be queued'))
        })
      return
    }
    const problem = promptProblem(text)
    if (problem) {
      runtime.setSession((current) => failTurn(current, problem))
      return
    }
    clearBranchDraftRef.current()
    busyRef.current = true
    void runTurn(
      imageDisplayText(text, images),
      text,
      runtime.conversationIdRef.current,
      undefined,
      images,
    )
  }

  function startSkillTurn(display: string, submitted: string): void {
    if (busyRef.current) return
    busyRef.current = true
    void runTurn(display, submitted)
  }

  async function runTurn(
    display: string,
    submitted = display,
    id = runtime.conversationIdRef.current,
    resumeCommand?: string,
    images: readonly ImageAttachment[] = [],
  ): Promise<void> {
    if (!id || runnersRef.current.has(id)) return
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
    if (id === runtime.conversationIdRef.current) {
      busyRef.current = true
      runtime.hideSelectedQuestion()
    }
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
            runtime.updateConversation(id, (current) =>
              failTurn(current, plain(ack.error || 'model rejected')),
            )
            return
          }
          if (id === runtime.conversationIdRef.current) models.acceptTurnModel(send.model)
        }
        if (send.thinking) {
          const ack = await setThinking(url, id, send.thinking, stop.signal)
          if (!ack.accepted) {
            runtime.updateConversation(id, (current) =>
              failTurn(current, plain(ack.error || 'thinking rejected')),
            )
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
        const ack = await submit(url, id, submitted, images, stop.signal)
        if (!ack.accepted) {
          const reason = ack.error.trim() || 'rejected'
          warn('submit rejected', { commandId: ack.commandId, error: reason })
          runtime.updateConversation(id, (current) => failTurn(current, reason))
          return
        }
        commandId = ack.commandId
        info('submit', { commandId: ack.commandId })
        runtime.updateConversation(id, (current) => noteCommand(current, ack.commandId))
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
          stream = await reconnectEventStream(url, id, after, stop.signal)
          continue
        }
        if (batch === null) {
          await stream.close()
          stream = await reconnectEventStream(url, id, after, stop.signal)
          continue
        }
        let resync = false
        for (const envelope of batch) {
          if (envelope.eventSeq > after) after = envelope.eventSeq
          const event = envelope.event?.event
          if (event?.case === 'promptStarted' || event?.case === 'promptCancelled') {
            runtime.setPendingCount((count) => Math.max(0, count - 1))
          }
          if (event?.case === 'error') {
            const message = event.value.message
            if (message === 'event log gap' || message === 'event stream lagged') {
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
            debug('event', { kind: view.kind, commandId })
          } else info('event', { kind: view.kind, commandId })
          if (view.kind === 'question') {
            const answered = answeredQuestionsRef.current.get(id) ?? new Set()
            if (!answered.has(view.question.requestId)) {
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
            await paint()
            if (stop.signal.aborted) break
          }
        }
        if (resync) {
          await stream.close()
          stream = await reconnectEventStream(url, id, after, stop.signal)
          continue
        }
        if (finished) return
      }
      if (!finished) {
        runtime.updateConversation(id, (current) =>
          current.busy
            ? failTurn(current, stop.signal.aborted ? 'turn cancelled' : 'server unavailable')
            : current,
        )
      }
    } catch (err) {
      if (isAbort(err)) {
        runtime.updateConversation(id, (current) =>
          current.busy ? failTurn(current, 'turn cancelled') : current,
        )
        return
      }
      const message = err instanceof ClientError ? err.message : 'server unavailable'
      if (message === 'server unavailable') setLink('offline')
      warn('request failed', { error: message })
      runtime.updateConversation(id, (current) => failTurn(current, message))
    } finally {
      runnersRef.current.delete(id)
      runtime.clearStoredQuestion(id)
      answeredQuestionsRef.current.delete(id)
      if (id === runtime.conversationIdRef.current) {
        busyRef.current = false
        runtime.hideSelectedQuestion()
        answeringQuestion.current = null
        await runtime.reloadAfterTurn(id)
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
