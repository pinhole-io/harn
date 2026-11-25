/** C0 except newline, DEL, C1, and bidi overrides. Newlines stay for wrapped text. */
const UNSAFE = /[\u0000-\u0009\u000b-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g

/** Strip terminal controls, including CR, C1, and bidi overrides. */
export function sanitizeTerminalText(value: string): string {
  return value.replace(UNSAFE, '')
}
