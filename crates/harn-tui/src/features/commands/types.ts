export type SlashSkill = {
  id: string
  description: string
  body: string
}

export type SlashItem = {
  id: string
  group: 'Commands' | 'Skills'
  description: string
  kind:
    | 'help'
    | 'config'
    | 'conversations'
    | 'clear'
    | 'new'
    | 'compact'
    | 'fork'
    | 'branch'
    | 'tree'
    | 'skill'
}

export type SlashRun =
  | { kind: 'prompt' }
  | { kind: 'empty' }
  | { kind: 'help' }
  | { kind: 'config' }
  | { kind: 'conversations' }
  | { kind: 'clear' }
  | { kind: 'new' }
  | { kind: 'compact'; instructions: string }
  | { kind: 'fork' }
  | { kind: 'branch' }
  | { kind: 'tree' }
  | { kind: 'skill'; display: string; submitted: string }
  | { kind: 'unknown' }
