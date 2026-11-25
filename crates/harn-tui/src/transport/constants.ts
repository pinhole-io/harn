export const SOURCE = 'tui'
export const PROTOBUF_CONTENT_TYPE = 'application/x-protobuf'
export const EVENT_STREAM_CONTENT_TYPE = 'application/x-harn-events'

export const DEFAULT_RESPONSE_LIMIT = 1024 * 1024
export const CONVERSATION_SNAPSHOT_RESPONSE_LIMIT = 32 * 1024 * 1024
/** Bound for one HTTP request. Event streams stay open after the headers arrive. */
export const REQUEST_TIMEOUT_MS = 30_000
