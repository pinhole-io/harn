import { createCliRenderer } from '@opentui/core'
import { createRoot } from '@opentui/react'
import { App } from './app/App'
import { parseArgs } from './platform/args'
import { info, openLog, warn } from './platform/log'
import { enableCodeHighlight } from './rendering/codeHighlight'
import { TARGET_FPS } from './rendering/frameRate'

async function main(): Promise<void> {
  let url: string
  try {
    url = parseArgs(process.argv.slice(2)).url
  } catch (err) {
    const message = err instanceof Error ? err.message : 'invalid arguments'
    process.stderr.write(`${message}\n`)
    process.exitCode = 1
    return
  }
  openLog()
  info('start', { url })
  try {
    await enableCodeHighlight()
  } catch (err) {
    const message = err instanceof Error ? err.message : 'code highlight failed'
    warn('code highlight unavailable', { error: message })
  }
  let resolveRestored = () => {}
  const restored = new Promise<void>((resolve) => {
    resolveRestored = resolve
  })
  const renderer = await createCliRenderer({
    consoleMode: 'disabled',
    exitOnCtrlC: false,
    maxFps: TARGET_FPS,
    onDestroy: () => resolveRestored(),
    targetFps: TARGET_FPS,
  })
  let quitting = false
  const quit = () => {
    if (quitting) return
    quitting = true
    try {
      renderer.disableKittyKeyboard()
    } catch {
      // The renderer can already be gone.
    }
    if (!renderer.isDestroyed) renderer.destroy()
    let left = false
    const finish = () => {
      if (left) return
      left = true
      process.stdout.write('', () => {
        process.exit(0)
      })
      setTimeout(() => {
        process.exit(0)
      }, 200)
    }
    const timer = setTimeout(finish, 1000)
    void restored.then(() => {
      clearTimeout(timer)
      finish()
    })
  }
  process.on('SIGINT', quit)
  createRoot(renderer).render(<App url={url} onQuit={quit} />)
}

main().catch((err: unknown) => {
  const message = err instanceof Error ? err.message : 'start failed'
  warn('start failed', { error: message })
  process.stderr.write(`${message}\n`)
  process.exitCode = 1
})
