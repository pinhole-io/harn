export type ReasoningEffort = 'none' | 'minimal' | 'low' | 'medium' | 'high' | 'xhigh' | 'max'

const ORDER: ReasoningEffort[] = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max']

export function parseReasoningEffort(value: string | undefined): ReasoningEffort | undefined {
  const normalized = value?.trim().toLowerCase() as ReasoningEffort | undefined
  return normalized && ORDER.includes(normalized) ? normalized : undefined
}

/** Levels published by the server for one model. An empty list keeps every level. */
export function reasoningChoices(levels: readonly string[] | undefined): ReasoningEffort[] {
  if (!levels || levels.length === 0) return [...ORDER]
  const choices = levels
    .map((level) => parseReasoningEffort(level))
    .filter((level): level is ReasoningEffort => level !== undefined)
  return choices.length > 0 ? choices : [...ORDER]
}

/** Keep `effort` when the published list allows it. Otherwise step down. */
export function reasoningForModel(
  levels: readonly string[] | undefined,
  effort: string,
): ReasoningEffort {
  const choices = reasoningChoices(levels)
  const parsed = parseReasoningEffort(effort)
  if (parsed && choices.includes(parsed)) return parsed
  const index = parsed ? ORDER.indexOf(parsed) : ORDER.indexOf('none')
  for (let i = index; i >= 0; i -= 1) {
    const candidate = ORDER[i]
    if (candidate && choices.includes(candidate)) return candidate
  }
  return choices[0] ?? 'none'
}
