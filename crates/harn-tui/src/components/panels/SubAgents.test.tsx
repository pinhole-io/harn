import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'
import {
  SubAgentProfile,
  SubAgentState,
  type SubAgentSummary,
  SubAgentSummarySchema,
} from '../../gen/harn_pb'
import { subAgentLabel } from './SubAgents'

function summary(state: SubAgentState): SubAgentSummary {
  return create(SubAgentSummarySchema, {
    id: 'agent-1',
    label: 'project-exploration',
    profile: SubAgentProfile.EXPLORER,
    agentId: 'harn/explorer',
    state,
  })
}

test('the composer gets a compact sub-agent status', () => {
  expect(subAgentLabel([])).toBe('')
  expect(subAgentLabel([summary(SubAgentState.RUNNING)])).toBe(
    'agent running · Ctrl+A (cancel agent)',
  )
  expect(subAgentLabel([summary(SubAgentState.RUNNING), summary(SubAgentState.QUEUED)])).toBe(
    '2 agents active · Ctrl+A (cancel agent)',
  )
  expect(subAgentLabel([summary(SubAgentState.COMPLETED)])).toBe('agent completed')
  expect(subAgentLabel([summary(SubAgentState.INTERRUPTED)])).toBe('agent interrupted · Ctrl+R')
})
