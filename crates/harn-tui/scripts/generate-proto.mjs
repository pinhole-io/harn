import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const protoDir = path.resolve(root, '../../proto')
const protoFile = 'harn.proto'
const outDir = path.join(root, 'src', 'gen')
const pluginExt = process.platform === 'win32' ? '.cmd' : ''
const pluginPath = path.join(root, 'node_modules', '.bin', `protoc-gen-es${pluginExt}`)

if (!existsSync(path.join(protoDir, protoFile))) {
  console.error(`Cannot find ${protoFile} in ${protoDir}`)
  process.exit(1)
}

mkdirSync(outDir, { recursive: true })

const result = spawnSync(
  'protoc',
  [
    `--es_out=${outDir}`,
    '--es_opt=target=ts',
    `-I${protoDir}`,
    `--plugin=protoc-gen-es=${pluginPath}`,
    protoFile,
  ],
  { cwd: root, stdio: 'inherit' },
)

if (result.error) {
  console.error(`Failed to run protoc: ${result.error.message}`)
  process.exit(1)
}
if (result.status !== 0) process.exit(result.status ?? 1)
