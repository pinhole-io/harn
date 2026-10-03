import type { QuestionPromptProps } from './QuestionPrompt'
import { QuestionPrompt } from './QuestionPrompt'

/** Render a bounded approval request without exposing tool input contents. */
export function ApprovalPrompt(props: QuestionPromptProps) {
  return <QuestionPrompt {...props} />
}
