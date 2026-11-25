import { chmodSync, mkdirSync, renameSync, writeFileSync } from 'node:fs'
import path from 'node:path'

/** Write `text` by creating a temp file, then renaming it onto `file`. */
export function writePrivateFile(home: string, file: string, text: string): void {
  mkdirSync(home, { recursive: true, mode: 0o700 })
  chmodSync(home, 0o700)
  const tmp = path.join(home, `.${path.basename(file)}.${process.pid}.tmp`)
  writeFileSync(tmp, text, { mode: 0o600 })
  chmodSync(tmp, 0o600)
  renameSync(tmp, file)
  chmodSync(file, 0o600)
}
