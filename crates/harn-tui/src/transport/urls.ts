export function endpoint(baseUrl: string, path: string): string {
  return new URL(path, `${baseUrl}/`).toString()
}

export function conversationPath(conversationId: string): string {
  return `/v1/conversations/${encodeURIComponent(conversationId)}`
}

export function conversationFocusPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/focus`
}

export function conversationEventsPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/events`
}

export function conversationCommandPath(conversationId: string): string {
  return `${conversationPath(conversationId)}/command`
}

/** Sessionless mode uses the hub command route. */
export function commandPath(conversationId: string): string {
  if (!conversationId) return '/v1/command'
  return conversationCommandPath(conversationId)
}

/** Sessionless mode uses the hub event route. */
export function eventsPath(conversationId: string): string {
  if (!conversationId) return '/v1/events'
  return conversationEventsPath(conversationId)
}
