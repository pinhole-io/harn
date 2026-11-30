import { type SessionEntry, type SessionSnapshot, type SubAgentSummary } from '../../gen/harn_pb'
import { imageDisplayText } from '../attachments'
import { toolView } from './events'
import { capTranscript } from './reducer'
import { mergeToolView } from './tools'
import type { BranchChoice, Line, Session, UsageCounts } from './types'

/** Entries from the root to the current leaf. */
export function activeEntries(snapshot: SessionSnapshot): SessionEntry[] {
  if (!snapshot.leafId) return []
  const byId = new Map(snapshot.entries.map((entry) => [entry.id, entry]))
  const reversed: SessionEntry[] = []
  const seen = new Set<string>()
  let cursor = snapshot.leafId
  while (cursor && !seen.has(cursor)) {
    const entry = byId.get(cursor)
    if (!entry) break
    seen.add(cursor)
    reversed.push(entry)
    cursor = entry.parentId
  }
  return reversed.reverse()
}

/** Render the active path with the live transcript line model. */
export function sessionFromSnapshot(
  snapshot: SessionSnapshot,
  agents: readonly SubAgentSummary[] = [],
): Session {
  let lines: Line[] = []
  let usage: UsageCounts | null = null
  for (const entry of activeEntries(snapshot)) {
    const body = entry.body
    if (body.case === 'user') {
      lines.push({
        role: 'user',
        text: imageDisplayText(body.value.text, body.value.images),
      })
    } else if (body.case === 'assistant') {
      if (body.value.reasoning) lines.push({ role: 'reasoning', text: body.value.reasoning })
      lines.push({ role: 'assistant', text: body.value.text })
      if (body.value.promptTokens !== undefined) {
        usage = { prompt: body.value.promptTokens, cached: body.value.cachedTokens ?? 0 }
      }
    } else if (body.case === 'tool') {
      const view = toolView(body.value)
      if (view.kind === 'tool') {
        lines = mergeToolView(lines, view, 0)
      }
    } else if (body.case === 'compaction') {
      lines.push({ role: 'assistant', text: `Summary: ${body.value.summary}` })
    } else if (body.case === 'branchSummary' && body.value.summary) {
      lines.push({ role: 'assistant', text: `Branch: ${body.value.summary}` })
    } else if (body.case === 'failure') {
      lines.push({ role: 'error', text: body.value.text })
    }
  }
  return {
    lines: capTranscript(lines),
    busy: false,
    commandId: null,
    sawDelta: false,
    usage,
    agents: [...agents],
  }
}

/** User messages in the file, including ones off the active path. */
export function branchChoices(snapshot: SessionSnapshot): BranchChoice[] {
  const active = new Set(activeEntries(snapshot).map((entry) => entry.id))
  const choices: BranchChoice[] = []
  for (const entry of snapshot.entries) {
    if (entry.body.case !== 'user') continue
    const text = imageDisplayText(entry.body.value.text, entry.body.value.images)
      .replace(/\s+/g, ' ')
      .trim()
    choices.push({
      id: entry.id,
      text: text.length > 80 ? text.slice(0, 80) : text,
      active: active.has(entry.id),
    })
  }
  return choices
}

/** All visible session entries for Pi-style tree navigation. */
export function treeChoices(snapshot: SessionSnapshot): BranchChoice[] {
  const active = new Set(activeEntries(snapshot).map((entry) => entry.id))
  const choices: BranchChoice[] = []
  for (const entry of snapshot.entries) {
    const text = treeEntryText(entry)
    if (!text) continue
    choices.push({
      id: entry.id,
      text: clipChoice(text),
      active: active.has(entry.id),
    })
  }
  return choices
}

function treeEntryText(entry: SessionEntry): string | null {
  switch (entry.body.case) {
    case 'user':
      return imageDisplayText(entry.body.value.text, entry.body.value.images)
    case 'assistant':
      return `assistant: ${entry.body.value.text}`
    case 'tool':
      return `tool: ${entry.body.value.name}`
    case 'modelChange':
      return `model: ${entry.body.value.model}`
    case 'thinkingChange':
      return `thinking: ${entry.body.value.thinkingLevel}`
    case 'compaction':
      return `summary: ${entry.body.value.summary}`
    case 'branchSummary':
      return entry.body.value.summary ? `branch: ${entry.body.value.summary}` : null
    default:
      return null
  }
}

function clipChoice(text: string): string {
  const compact = text.replace(/\s+/g, ' ').trim()
  return compact.length > 80 ? compact.slice(0, 80) : compact
}
