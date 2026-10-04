import path from 'node:path'

import { parseArgs } from '../src/platform/args'

async function main(): Promise<void> {
  const args = parseArgs(process.argv.slice(2))
  const entry = path.join(import.meta.dir, '..', 'src', 'index.tsx')
  const command = ['bun', 'run', entry, '--url', args.url]
  if (args.conversation) command.push('--conversation', args.conversation)

  const child = Bun.spawn(command, {
    cwd: path.join(import.meta.dir, '..'),
    stdin: 'inherit',
    stdout: 'inherit',
    stderr: 'inherit',
  })
  process.exitCode = await child.exited
}

main().catch((error: unknown) => {
  const message = error instanceof Error ? error.message : 'failed to launch harn'
  process.stderr.write(`${message}\n`)
  process.exitCode = 1
})
