import { createCliRenderer } from '@opentui/core'
import { createRoot } from '@opentui/react'
import { App } from './app/App'
import { parseArgs } from './platform/args'
import { HerdrReporter } from './platform/herdr'
import { info, openLog, warn } from './platform/log'
import { enableCodeHighlight } from './rendering/codeHighlight'
import { TARGET_FPS } from './rendering/frameRate'

async function main(): Promise<void> {
  let args: ReturnType<typeof parseArgs>
  try {
    args = parseArgs(process.argv.slice(2))
  } catch (err) {
    const message = err instanceof Error ? err.message : 'invalid arguments'
    process.stderr.write(`${message}\n`)
    process.exitCode = 1
    return
  }
  const { conversation, url } = args
  openLog()
  info('start', { url })
  const herdr = new HerdrReporter()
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
  const quit = (exitCode = 0, errorMessage?: string) => {
    if (quitting) return
    quitting = true
    const released = herdr.release()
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
      if (errorMessage) process.stderr.write(`${errorMessage}\n`)
      process.stdout.write('', () => {
        process.exit(exitCode)
      })
      setTimeout(() => {
        process.exit(exitCode)
      }, 200)
    }
    const timer = setTimeout(finish, 1000)
    void Promise.all([restored, released]).then(() => {
      clearTimeout(timer)
      finish()
    })
  }
  process.on('SIGINT', () => {
    quit()
  })
  createRoot(renderer).render(
    <App
      url={url}
      herdr={herdr}
      initialConversation={conversation}
      onFatal={(message) => quit(1, message)}
      onQuit={quit}
    />,
  )
}

main().catch((err: unknown) => {
  const message = err instanceof Error ? err.message : 'start failed'
  warn('start failed', { error: message })
  process.stderr.write(`${message}\n`)
  process.exitCode = 1
})
