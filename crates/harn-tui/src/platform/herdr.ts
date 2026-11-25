import { DEFAULT_URL } from './args'

export type HerdrAgentState = 'blocked' | 'idle' | 'working'

export interface HerdrAgentReport {
  state: HerdrAgentState
  conversationId?: string
  message?: string
  url: string
}

type RunCommand = (argv: readonly string[]) => Promise<boolean>

interface HerdrContext {
  binary: string
  paneId: string
}

const COMMAND_TIMEOUT_MS = 500
const SOURCE = 'harn'
const AGENT = 'harn'

let lastSequence = BigInt(Date.now()) * 1_000_000n

function nextSequence(): string {
  lastSequence += 1n
  return lastSequence.toString()
}

function contextFromEnvironment(env: NodeJS.ProcessEnv): HerdrContext | null {
  if (env.HERDR_ENV !== '1' || !env.HERDR_BIN_PATH || !env.HERDR_PANE_ID) return null
  if (!safeValue(env.HERDR_BIN_PATH) || !safeValue(env.HERDR_PANE_ID)) return null
  return {
    binary: env.HERDR_BIN_PATH,
    paneId: env.HERDR_PANE_ID,
  }
}

async function runCommand(argv: readonly string[]): Promise<boolean> {
  if (argv.length === 0 || argv.some((arg) => !safeArg(arg))) return false
  let child: ReturnType<typeof Bun.spawn>
  try {
    child = Bun.spawn([...argv], {
      stdin: 'ignore',
      stdout: 'ignore',
      stderr: 'ignore',
    })
  } catch {
    return false
  }

  const timeout = setTimeout(() => {
    try {
      child.kill()
    } catch {
      // The process already exited.
    }
  }, COMMAND_TIMEOUT_MS)
  timeout.unref?.()
  try {
    return (await child.exited) === 0
  } catch {
    return false
  } finally {
    clearTimeout(timeout)
  }
}

function safeArg(value: string): boolean {
  if (value.length === 0 || value.length > 1024) return false
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index)
    if (code <= 0x1f || code === 0x7f) return false
  }
  return true
}

/** A value that must not be read as a flag. */
function safeValue(value: string): boolean {
  return safeArg(value) && !value.startsWith('-')
}

function safeState(value: string): value is HerdrAgentState {
  return value === 'blocked' || value === 'idle' || value === 'working'
}

function safeUrl(value: string): boolean {
  if (!safeArg(value) || /\s/.test(value)) return false
  try {
    const parsed = new URL(value)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:'
  } catch {
    return false
  }
}

function reportKey(report: HerdrAgentReport): string {
  return JSON.stringify(report)
}

export class HerdrReporter {
  private readonly context: HerdrContext | null
  private readonly run: RunCommand
  private draining: Promise<void> | null = null
  private lastReportKey = ''
  private pending: HerdrAgentReport | null = null
  private released = false
  private resumeUnsupported = false

  constructor(env: NodeJS.ProcessEnv = process.env, runner: RunCommand = runCommand) {
    this.context = contextFromEnvironment(env)
    this.run = runner
  }

  report(report: HerdrAgentReport): Promise<void> {
    if (!this.context || this.released) return Promise.resolve()
    const key = reportKey(report)
    if (key === this.lastReportKey) return this.draining ?? Promise.resolve()
    this.lastReportKey = key
    this.pending = report
    if (!this.draining) {
      this.draining = this.drain().finally(() => {
        this.draining = null
      })
    }
    return this.draining
  }

  async release(): Promise<void> {
    if (!this.context || this.released) return
    this.released = true
    this.pending = null
    await this.run([
      this.context.binary,
      'pane',
      'release-agent',
      this.context.paneId,
      '--source',
      SOURCE,
      '--agent',
      AGENT,
      '--seq',
      nextSequence(),
    ])
  }

  private async drain(): Promise<void> {
    while (this.pending && !this.released) {
      const report = this.pending
      this.pending = null
      await this.send(report)
    }
  }

  private async send(report: HerdrAgentReport): Promise<void> {
    if (!this.context) return
    if (!safeState(report.state) || !safeUrl(report.url)) return
    if (report.message !== undefined && !safeValue(report.message)) return
    if (report.conversationId !== undefined && !safeValue(report.conversationId)) return
    const base = [
      this.context.binary,
      'pane',
      'report-agent',
      this.context.paneId,
      '--source',
      SOURCE,
      '--agent',
      AGENT,
      '--state',
      report.state,
      '--seq',
      nextSequence(),
    ]
    if (report.message) base.push('--message', report.message)
    if (!report.conversationId) {
      await this.run(base)
      return
    }

    base.push('--agent-session-id', report.conversationId)
    if (this.resumeUnsupported) {
      await this.run(base)
      return
    }

    const resume = ['harn', 'tui', '--conversation', report.conversationId]
    if (report.url !== DEFAULT_URL) resume.push('--url', report.url)
    if (await this.run([...base, '--', ...resume])) return

    // Herdr before 0.9.2 does not accept resume argv. Keep lifecycle state
    // working there, and retry resume support after the TUI restarts.
    if (await this.run(base)) this.resumeUnsupported = true
  }
}
