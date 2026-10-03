import { SubAgentState, type SubAgentSummary } from '../../gen/harn_pb'

function terminal(state: SubAgentState): boolean {
  return (
    state === SubAgentState.COMPLETED ||
    state === SubAgentState.FAILED ||
    state === SubAgentState.CANCELLED ||
    state === SubAgentState.INTERRUPTED
  )
}

function stateLabel(state: SubAgentState): string {
  switch (state) {
    case SubAgentState.QUEUED:
      return 'queued'
    case SubAgentState.RUNNING:
      return 'running'
    case SubAgentState.WAITING_FOR_APPROVAL:
      return 'needs approval'
    case SubAgentState.CANCELLING:
      return 'cancelling'
    case SubAgentState.COMPLETED:
      return 'completed'
    case SubAgentState.FAILED:
      return 'failed'
    case SubAgentState.CANCELLED:
      return 'cancelled'
    case SubAgentState.INTERRUPTED:
      return 'interrupted'
    default:
      return 'unknown'
  }
}

export function subAgentLabel(agents: readonly SubAgentSummary[]): string {
  const active = agents.filter((agent) => !terminal(agent.state))
  if (active.length > 1) return `${active.length} agents active · Ctrl+A`
  const running = active[0]
  if (running) return `agent ${stateLabel(running.state)} · Ctrl+A`
  const latest = agents.at(-1)
  if (!latest) return ''
  const resume =
    latest.state === SubAgentState.FAILED ||
    latest.state === SubAgentState.CANCELLED ||
    latest.state === SubAgentState.INTERRUPTED
  return `agent ${stateLabel(latest.state)}${resume ? ' · Ctrl+R' : ''}`
}
