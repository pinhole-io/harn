import { useEffect, useMemo, useRef, useState } from 'react'
import { wrapPickerIndex } from '../../components/overlays/pickerNavigation'
import { composerSize } from '../../rendering/labels'
import { promptProblem } from '../chat'
import { helpText, resolveSlash, slashChoice, slashItems, slashQuery } from './catalog'
import { BUILTIN_SKILLS, loadSkills } from './skills'
import type { SlashItem, SlashRun, SlashSkill } from './types'

type SlashHost = {
  busy: boolean
  pickerOpen: boolean
  workspace: string
  sessionsEnabled: boolean
  onHelp: (text: string) => void
  onConfig: () => void
  onConversations: () => void
  onClear: () => void
  onNew: () => void
  onCompact: (instructions: string) => void
  onFork: () => void
  onBranch: () => void
  onTree: () => void
  onError: (message: string) => void
  onSkill: (display: string, submitted: string) => void
}

export function useSlash(host: SlashHost): {
  open: boolean
  openRef: { current: boolean }
  composerRows: number
  items: SlashItem[]
  selected: number
  onDraft: (text: string) => void
  onSlashKey: (key: 'up' | 'down' | 'esc') => void
  onSlashEnter: () => string | false
  consume: (text: string) => boolean
  hold: () => void
} {
  const [draft, setDraft] = useState('')
  const [held, setHeld] = useState<string | null>(null)
  const [skills, setSkills] = useState<SlashSkill[]>(() =>
    loadSkills(process.env, BUILTIN_SKILLS, host.workspace),
  )
  const [selected, setSelected] = useState(0)
  const hostRef = useRef(host)
  hostRef.current = host
  const draftRef = useRef(draft)
  draftRef.current = draft
  const skillsRef = useRef(skills)
  skillsRef.current = skills
  const selectedRef = useRef(selected)
  selectedRef.current = selected
  const query = slashQuery(draft)
  const open = query !== null && held !== draft && !host.busy && !host.pickerOpen
  const openRef = useRef(open)
  openRef.current = open
  const items = useMemo(
    () => (query === null ? [] : slashItems(skills, query, host.sessionsEnabled)),
    [host.sessionsEnabled, query, skills],
  )

  useEffect(() => {
    setSelected(0)
  }, [query])

  useEffect(() => {
    setSkills(loadSkills(process.env, BUILTIN_SKILLS, host.workspace))
  }, [host.workspace])

  useEffect(() => {
    if (!open) return
    setSkills(loadSkills(process.env, BUILTIN_SKILLS, hostRef.current.workspace))
  }, [open])

  function apply(action: SlashRun): void {
    const current = hostRef.current
    if (action.kind === 'prompt' || action.kind === 'empty') return
    if (action.kind === 'unknown') {
      current.onError('unknown command')
      return
    }
    if (action.kind === 'help') {
      current.onHelp(helpText(skillsRef.current, current.sessionsEnabled))
      return
    }
    if (action.kind === 'config') {
      current.onConfig()
      return
    }
    if (action.kind === 'conversations') {
      current.onConversations()
      return
    }
    if (action.kind === 'clear') {
      current.onClear()
      return
    }
    if (action.kind === 'new') {
      current.onNew()
      return
    }
    if (action.kind === 'compact') {
      current.onCompact(action.instructions)
      return
    }
    if (action.kind === 'fork') {
      current.onFork()
      return
    }
    if (action.kind === 'branch') {
      current.onBranch()
      return
    }
    if (action.kind === 'tree') {
      current.onTree()
      return
    }
    const problem = promptProblem(action.submitted)
    if (problem) {
      current.onError(problem)
      return
    }
    current.onSkill(action.display, action.submitted)
  }

  return {
    open,
    openRef,
    composerRows: composerSize(draft).box,
    items,
    selected,
    onDraft: setDraft,
    onSlashKey(key) {
      if (key === 'esc') {
        setHeld(draftRef.current)
        return
      }
      setSelected((current) => (key === 'up' ? current - 1 : current + 1))
    },
    onSlashEnter() {
      const currentQuery = slashQuery(draftRef.current)
      if (currentQuery === null) return false
      const rows = slashItems(skillsRef.current, currentQuery, hostRef.current.sessionsEnabled)
      const item = rows[wrapPickerIndex(selectedRef.current, rows.length)]
      if (!item) return false
      return slashChoice(item)
    },
    consume(text) {
      const action = resolveSlash(text, skillsRef.current, hostRef.current.sessionsEnabled)
      if (action.kind === 'prompt') return false
      apply(action)
      return true
    },
    hold() {
      setHeld(draftRef.current)
    },
  }
}
