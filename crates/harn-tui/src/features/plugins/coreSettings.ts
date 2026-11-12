import type { ConfigView } from '../../gen/harn_pb'

/** One core-menu write. An omitted field keeps the saved value. */
export type CoreConfigPatch = {
  skipApprovals?: boolean
  shellHost?: boolean
  delegateClientCapabilities?: boolean
  coordination?: string
  maxToolRounds?: number
  toolLoopRounds?: number
  maxParallelAgents?: number
  taskRetries?: number
  taskMaxSteps?: number
  taskMaxTokens?: number
  taskTimeoutSecs?: number
  runMaxSteps?: number
  runMaxTokens?: number
  runTimeoutSecs?: number
}

export const COORDINATION_CHOICES = ['single', 'orchestrate'] as const

export type CoreNumberSpec = {
  key: string
  label: string
  description: string
  min: number
  /** Upper bound. Absent means the field has no maximum. */
  max?: number
  fallback: number
  field: keyof CoreConfigPatch
}

export const CORE_NUMBERS: readonly CoreNumberSpec[] = [
  {
    key: 'max_tool_rounds',
    label: 'Max tool rounds',
    description: 'Model calls in one turn. Use 1 through 10000.',
    min: 1,
    max: 10000,
    fallback: 50,
    field: 'maxToolRounds',
  },
  {
    key: 'tool_loop_rounds',
    label: 'Tool loop rounds',
    description: 'Tool rounds in the chat ToolLoop lane. Use 1 through 10000.',
    min: 1,
    max: 10000,
    fallback: 250,
    field: 'toolLoopRounds',
  },
  {
    key: 'max_parallel_agents',
    label: 'Max parallel agents',
    description: 'Tasks started together. Use 1 or more.',
    min: 1,
    fallback: 3,
    field: 'maxParallelAgents',
  },
  {
    key: 'task_retries',
    label: 'Task retries',
    description: 'Fresh attempts after a failed task. Use 0 through 8.',
    min: 0,
    max: 8,
    fallback: 2,
    field: 'taskRetries',
  },
  {
    key: 'task_max_steps',
    label: 'Task step cap',
    description: 'Tool rounds for one task. Use 1 through 10000.',
    min: 1,
    max: 10000,
    fallback: 10_000,
    field: 'taskMaxSteps',
  },
  {
    key: 'task_max_tokens',
    label: 'Task token cap',
    description: 'Token ceiling for one task. Use 1 through 1000000.',
    min: 1,
    max: 1_000_000,
    fallback: 1_000_000,
    field: 'taskMaxTokens',
  },
  {
    key: 'task_timeout_secs',
    label: 'Task time cap (seconds)',
    description: 'Wall time for one task, in seconds. Use 1 through 86400.',
    min: 1,
    max: 86_400,
    fallback: 86_400,
    field: 'taskTimeoutSecs',
  },
  {
    key: 'run_max_steps',
    label: 'Run step cap',
    description: 'Tool rounds for one run. Use 1 through 10000.',
    min: 1,
    max: 10000,
    fallback: 10_000,
    field: 'runMaxSteps',
  },
  {
    key: 'run_max_tokens',
    label: 'Run token cap',
    description: 'Token ceiling for one run. Use 1 through 2000000.',
    min: 1,
    max: 2_000_000,
    fallback: 2_000_000,
    field: 'runMaxTokens',
  },
  {
    key: 'run_timeout_secs',
    label: 'Run time cap (seconds)',
    description: 'Wall time for one run, in seconds. Use 1 through 86400.',
    min: 1,
    max: 86_400,
    fallback: 86_400,
    field: 'runTimeoutSecs',
  },
]

export function coreNumberSpec(key: string): CoreNumberSpec | undefined {
  return CORE_NUMBERS.find((item) => item.key === key)
}

export function coreDelegatesClient(view: ConfigView): boolean {
  return view.core?.delegateClientCapabilities ?? true
}

export function coreCoordination(view: ConfigView): string {
  const value = view.core?.coordination?.trim()
  return value ? value : 'single'
}

export function coreNumber(view: ConfigView, spec: CoreNumberSpec): number {
  const value = readCoreNumber(view, spec.field)
  return typeof value === 'number' ? value : spec.fallback
}

export function coreNumberPatch(spec: CoreNumberSpec, value: number): CoreConfigPatch {
  switch (spec.field) {
    case 'maxToolRounds':
      return { maxToolRounds: value }
    case 'toolLoopRounds':
      return { toolLoopRounds: value }
    case 'maxParallelAgents':
      return { maxParallelAgents: value }
    case 'taskRetries':
      return { taskRetries: value }
    case 'taskMaxSteps':
      return { taskMaxSteps: value }
    case 'taskMaxTokens':
      return { taskMaxTokens: value }
    case 'taskTimeoutSecs':
      return { taskTimeoutSecs: value }
    case 'runMaxSteps':
      return { runMaxSteps: value }
    case 'runMaxTokens':
      return { runMaxTokens: value }
    case 'runTimeoutSecs':
      return { runTimeoutSecs: value }
    default:
      return {}
  }
}

export function parseCoreNumber(spec: CoreNumberSpec, draft: string): number | string {
  const range =
    spec.max === undefined
      ? `Enter a whole number of ${spec.min} or more.`
      : `Enter a whole number from ${spec.min} to ${spec.max}.`
  if (!/^\d+$/.test(draft.trim())) return range
  const value = Number(draft.trim())
  const aboveMax = spec.max !== undefined && value > spec.max
  if (!Number.isSafeInteger(value) || value < spec.min || aboveMax) return range
  return value
}

function readCoreNumber(view: ConfigView, field: keyof CoreConfigPatch): number | undefined {
  const core = view.core
  if (!core) return undefined
  switch (field) {
    case 'maxToolRounds':
      return core.maxToolRounds
    case 'toolLoopRounds':
      return core.toolLoopRounds
    case 'maxParallelAgents':
      return core.maxParallelAgents
    case 'taskRetries':
      return core.taskRetries
    case 'taskMaxSteps':
      return core.taskMaxSteps
    case 'taskMaxTokens':
      return core.taskMaxTokens
    case 'taskTimeoutSecs':
      return core.taskTimeoutSecs
    case 'runMaxSteps':
      return core.runMaxSteps
    case 'runMaxTokens':
      return core.runMaxTokens
    case 'runTimeoutSecs':
      return core.runTimeoutSecs
    default:
      return undefined
  }
}
