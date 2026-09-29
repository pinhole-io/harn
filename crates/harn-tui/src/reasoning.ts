export type ReasoningEffort = 'none' | 'minimal' | 'low' | 'medium' | 'high' | 'xhigh' | 'max'

const ORDER: ReasoningEffort[] = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max']
const GPT5: ReasoningEffort[] = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh']
const O_SERIES: ReasoningEffort[] = ['low', 'medium', 'high']
const DEEPSEEK: ReasoningEffort[] = ['none', 'low', 'medium', 'high', 'max']

function table(name: string): ReasoningEffort[] | null {
  if (name.startsWith('gpt-5') || name.includes('gpt-5.')) return GPT5
  if (
    name.startsWith('o1') ||
    name.startsWith('o3') ||
    name.startsWith('o4') ||
    name.includes('-o1') ||
    name.includes('-o3') ||
    name.includes('-o4')
  ) {
    return O_SERIES
  }
  if (name.includes('deepseek') || name.startsWith('runinfra:')) return DEEPSEEK
  return null
}

/** Levels this model accepts. An unknown model gets the full list. */
export function reasoningChoices(model: string): ReasoningEffort[] {
  const name = model.trim().toLowerCase()
  const split = name.indexOf(':')
  const bare = split > 0 ? name.slice(split + 1) : name
  return table(bare) ?? table(name) ?? [...ORDER]
}

export function parseReasoningEffort(value: string | undefined): ReasoningEffort | undefined {
  const normalized = value?.trim().toLowerCase() as ReasoningEffort | undefined
  return normalized && ORDER.includes(normalized) ? normalized : undefined
}

/** Keep `effort` when the model allows it. Otherwise step down to a supported level. */
export function reasoningForModel(model: string, effort: string): ReasoningEffort {
  const choices = reasoningChoices(model)
  const parsed = parseReasoningEffort(effort)
  if (parsed && choices.includes(parsed)) return parsed
  const index = parsed ? ORDER.indexOf(parsed) : ORDER.indexOf('none')
  for (let i = index; i >= 0; i -= 1) {
    const candidate = ORDER[i]
    if (candidate && choices.includes(candidate)) return candidate
  }
  return choices[0] ?? 'none'
}
