import type { SubAgentSummary } from '../../gen/harn_pb'

export type View =
  | { kind: 'ignore' }
  | { kind: 'delta'; text: string }
  | { kind: 'reasoning'; text: string }
  | { kind: 'assistant'; text: string; usage?: UsageCounts }
  | { kind: 'error'; text: string }
  | {
      kind: 'tool'
      name: string
      detail: string
      state: ToolState
      diff?: string
      callId?: string
      owner?: string
    }
  | { kind: 'question'; question: InputQuestion }
  | { kind: 'subAgent'; summary: SubAgentSummary }

export type Role = 'user' | 'assistant' | 'reasoning' | 'error' | 'tool'

export type ToolState = 'run' | 'ok' | 'fail'

export type InputQuestion =
  | { requestId: string; agentId?: string; prompt: string; kind: 'text' }
  | { requestId: string; agentId?: string; prompt: string; kind: 'boolean'; defaultValue: boolean }
  | {
      requestId: string
      agentId?: string
      prompt: string
      kind: 'select'
      options: { value: string; label: string }[]
    }
  | {
      requestId: string
      agentId?: string
      prompt: string
      kind: 'approval'
      tool: string
      resources: string[]
      detail: string
    }

export type Line = {
  role: Role
  text: string
  toolName?: string
  toolState?: ToolState
  toolStarted?: number
  toolMs?: number
  /** Multi-line patch body for apply_patch. */
  toolDiff?: string
  toolCallId?: string
  toolOwner?: string
}

export type UsageCounts = {
  prompt: number
  cached: number
}

export type Session = {
  lines: Line[]
  busy: boolean
  commandId: string | null
  sawDelta: boolean
  usage: UsageCounts | null
  agents: SubAgentSummary[]
}

export type BranchChoice = {
  id: string
  text: string
  active: boolean
}

export function emptySession(): Session {
  return { lines: [], busy: false, commandId: null, sawDelta: false, usage: null, agents: [] }
}
