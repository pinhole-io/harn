export type QuestionAnswer =
  | { case: 'text'; value: string }
  | { case: 'boolean'; value: boolean }
  | { case: 'select'; value: string }
  | { case: 'cancelled'; value: boolean }
  | {
      case: 'approval'
      value: {
        decision: 'allow' | 'deny'
        scope: 'once' | 'session' | 'project'
      }
    }
