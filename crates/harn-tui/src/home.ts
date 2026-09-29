import path from 'node:path'

/** User directory. `HARN_HOME` wins. Otherwise the path is `~/.harn`. */
export function harnHome(env: NodeJS.ProcessEnv = process.env): string {
  const override = env.HARN_HOME?.trim()
  if (override) return override
  const home = env.HOME?.trim()
  return path.join(home || '.', '.harn')
}
