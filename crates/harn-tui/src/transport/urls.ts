export function endpoint(baseUrl: string, path: string): string {
  return new URL(path, `${baseUrl}/`).toString()
}

export function conversationPath(conversationId: string): string {
  return `/v1/conversations/${encodeURIComponent(conversationId)}`
}

export function conversationEventsPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/events`
}

export function conversationCommandPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/command`
}
