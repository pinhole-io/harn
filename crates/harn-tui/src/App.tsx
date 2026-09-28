import { useKeyboard } from '@opentui/react'
import { useEffect, useRef, useState } from 'react'
import { Composer } from './Composer'
import {
  applyView,
  beginTurn,
  emptySession,
  failTurn,
  noteCommand,
  promptProblem,
  type Session,
  viewEvent,
} from './chat'
import { ClientError, cancel, EventStream, fetchInfo, isAbort, submit } from './client'
import { EMPTY_PROMPT } from './labels'
import { debug, info, warn } from './log'
import { Transcript } from './Transcript'
import { theme } from './theme'

function paint(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0)
  })
}

export function App({ url, onQuit }: { url: string; onQuit: () => void }) {
  const [session, setSession] = useState<Session>(emptySession)
  const [link, setLink] = useState<'connected' | 'offline'>('offline')
  const sessionRef = useRef(session)
  sessionRef.current = session
  const busyRef = useRef(false)
  const turnRef = useRef(0)
  const cancelRef = useRef<(() => void) | null>(null)

  useEffect(() => {
    let alive = true
    void fetchInfo(url)
      .then(() => {
        if (alive) setLink('connected')
      })
      .catch(() => {
        if (alive) setLink('offline')
      })
    return () => {
      alive = false
    }
  }, [url])

  useKeyboard((key) => {
    if (key.eventType === 'release' || !key.ctrl || key.name !== 'c') return
    if (busyRef.current) cancelRef.current?.()
    onQuit()
  })

  function onSubmit(text: string): void {
    if (text === '/quit') {
      onQuit()
      return
    }
    if (busyRef.current) return
    const problem = promptProblem(text)
    if (problem) {
      setSession((current) => failTurn(current, problem))
      return
    }
    busyRef.current = true
    void runTurn(text)
  }

  async function runTurn(text: string): Promise<void> {
    const turn = turnRef.current + 1
    turnRef.current = turn
    setSession((current) => beginTurn(current, text))
    const stop = new AbortController()
    cancelRef.current = () => {
      void cancel(url).catch(() => undefined)
      stop.abort()
    }
    let stream: EventStream | null = null
    try {
      const server = await fetchInfo(url, stop.signal)
      setLink('connected')
      stream = await EventStream.open(url, server.lastEventSeq, stop.signal)
      const ack = await submit(url, text, stop.signal)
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
        const batch = await stream.nextBatch()
        if (batch === null) break
        for (const envelope of batch) {
          const view = viewEvent(envelope, ack.commandId)
          if (view.kind === 'ignore') continue
          if (view.kind === 'delta' || view.kind === 'reasoning') {
            debug('event', { kind: view.kind, commandId: ack.commandId })
          } else info('event', { kind: view.kind, commandId: ack.commandId })
          setSession((current) => applyView(current, view).session)
          if (view.kind === 'assistant' || view.kind === 'error') {
            finished = true
            break
          }
          if (view.kind === 'delta' || view.kind === 'reasoning') {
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
      }
      await stream?.close()
    }
  }

  const last = session.lines.at(-1)
  const empty = session.lines.length === 0
  const placeholder = session.busy && !session.sawDelta && last?.role !== 'reasoning'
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
      <Composer busy={session.busy} status={link} usage={session.usage} onSubmit={onSubmit} />
    </box>
  )
}
