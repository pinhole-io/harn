import { useEffect, useMemo, useRef, useState } from 'react'
import { wrapPickerIndex } from '../../components/overlays/pickerNavigation'
import { listPaths } from '../../transport/queries'
import { slashPending } from '../commands/catalog'
import { activeMention, filterMentions, insertMention } from './query'
import type { MentionRow } from './types'

export function useMention(
  blocked: boolean,
  url: string,
  workspace: string,
): {
  open: boolean
  openRef: { current: boolean }
  items: MentionRow[]
  selected: number
  onDraft: (text: string, cursor: number) => void
  onKey: (key: 'up' | 'down' | 'esc') => void
  onEnter: () => { text: string; cursor: number } | false
  hold: () => void
} {
  const [draft, setDraft] = useState('')
  const [cursor, setCursor] = useState(0)
  const [held, setHeld] = useState<string | null>(null)
  const [paths, setPaths] = useState<string[]>([])
  const [selected, setSelected] = useState(0)
  const draftRef = useRef(draft)
  draftRef.current = draft
  const cursorRef = useRef(cursor)
  cursorRef.current = cursor
  const selectedRef = useRef(selected)
  selectedRef.current = selected
  const pathsRef = useRef(paths)
  pathsRef.current = paths
  const mention = slashPending(draft) ? null : activeMention(draft, cursor)
  const query = mention?.query ?? null
  const open = mention !== null && held !== draft && !blocked
  const openRef = useRef(open)
  openRef.current = open
  const items = useMemo(() => (query === null ? [] : filterMentions(query, paths)), [paths, query])

  useEffect(() => {
    setSelected(0)
  }, [mention?.query])

  useEffect(() => {
    if (!workspace.trim()) {
      setPaths([])
      return
    }
    let alive = true
    void listPaths(url)
      .then((list) => {
        if (!alive) return
        setPaths(list.paths.filter((path) => path.trim()))
      })
      .catch(() => {
        if (alive) setPaths([])
      })
    return () => {
      alive = false
    }
  }, [url, workspace])

  return {
    open,
    openRef,
    items,
    selected,
    onDraft(text, nextCursor) {
      setDraft(text)
      setCursor(nextCursor)
    },
    onKey(key) {
      if (key === 'esc') {
        setHeld(draftRef.current)
        return
      }
      setSelected((current) => (key === 'up' ? current - 1 : current + 1))
    },
    onEnter() {
      const current = activeMention(draftRef.current, cursorRef.current)
      if (!current) return false
      const rows = filterMentions(current.query, pathsRef.current)
      const item = rows[wrapPickerIndex(selectedRef.current, rows.length)]
      if (!item) return false
      const next = insertMention(draftRef.current, current, item.id)
      setHeld(next.text)
      return next
    },
    hold() {
      setHeld(draftRef.current)
    },
  }
}
