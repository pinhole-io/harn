export type MentionQuery = {
  start: number
  end: number
  query: string
}

export type MentionRow = {
  id: string
  group: 'Files'
  label: string
  description: string
  kind: 'File' | 'Folder'
}
