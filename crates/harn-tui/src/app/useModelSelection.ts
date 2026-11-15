import { type RefObject, useEffect, useRef, useState } from 'react'

import { plain } from '../features/chat'
import { availableModels, toggleEnabled } from '../features/models/models'
import { reasoningForModel } from '../features/models/reasoning'
import type { CoreConfigPatch } from '../features/plugins/coreSettings'
import type { DispatchSchedule, ScheduleAction } from '../features/plugins/schedules'
import type { ModelChoice, SettingValue } from '../features/plugins/settings'
import type { ConfigView, ConversationSnapshot, ModelList, ServerInfo } from '../gen/harn_pb'
import { readEnabledModels, writeEnabledModels } from '../storage/enabledModels'
import {
  choiceToSend,
  keptModel,
  readSelection,
  type Selection,
  writeSelection,
} from '../storage/selection'
import {
  ClientError,
  fetchConfig,
  listModels,
  listSchedules,
  setModel,
  setThinking,
  updateCoreConfig,
  updatePluginEnabled,
  updatePluginSetting,
  updateSchedule,
} from '../transport'

export type ModelPickerState =
  | { page: 'commands' }
  | { page: 'models'; models: string[]; fromCommands: boolean }
  | { page: 'enabled'; models: string[] }
  | { page: 'reasoning' }
  | null

export type PluginConfigState = {
  view: ConfigView
  models: ModelChoice[]
  schedules: DispatchSchedule[]
  initialPage: 'plugins' | 'core'
}

export type TurnModelSelection = {
  model: string
  thinking: string
}

export type ModelSelectionController = {
  modelName: string
  thinking: string
  enabled: string[] | null
  /** Published context window for the current model, when the catalog has one. */
  contextTokens: number | null
  /** Reasoning levels published for the current model. */
  reasoningLevels: readonly string[]
  /** Catalog fetch state. Pending shows `?` on the meter. */
  catalogStatus: 'pending' | 'ready' | 'failed'
  picker: ModelPickerState
  pluginConfig: PluginConfigState | null
  isPickerOpen: () => boolean
  isPluginOpen: () => boolean
  captureBootstrapSelection: () => Selection | null
  setServerDefaults: (server: ServerInfo) => void
  loadCatalog: () => Promise<void>
  restoreBootstrap: (
    server: ServerInfo,
    saved: Selection | null,
    isAlive: () => boolean,
  ) => Promise<void>
  onConversationSelected: (snapshot: ConversationSnapshot | null) => void
  selectionForTurn: (selected: boolean, snapshot: ConversationSnapshot | null) => TurnModelSelection
  turnChoice: (
    server: ServerInfo,
    requested: TurnModelSelection,
    selected: boolean,
  ) => TurnModelSelection
  acceptTurnModel: (model: string) => void
  acceptTurnThinking: (thinking: string) => void
  openCommands: () => void
  openPluginSettings: (initialPage?: 'plugins' | 'core') => void
  closePluginSettings: () => void
  savePluginSetting: (pluginId: string, key: string, value: SettingValue) => Promise<void>
  saveCoreConfig: (update: CoreConfigPatch) => Promise<void>
  savePluginEnabled: (pluginId: string, enabled: boolean) => Promise<void>
  changeSchedule: (id: string, action: ScheduleAction) => Promise<void>
  openModels: (fromCommands: boolean) => void
  openEnabled: () => void
  openReasoning: () => void
  closePicker: () => void
  backToCommands: () => void
  chooseModel: (id: string) => void
  applyThinking: (level: string) => void
  toggleModel: (id: string) => void
}

type ModelSelectionHost = {
  isBusy: () => boolean
  onError: (message: string) => void
}

export function useModelSelection({
  url,
  conversationIdRef,
  busy,
  host,
}: {
  url: string
  conversationIdRef: RefObject<string>
  busy: boolean
  host: ModelSelectionHost
}): ModelSelectionController {
  const [modelName, setModelName] = useState('')
  const [thinking, setThinkingName] = useState('none')
  const [enabled, setEnabled] = useState<string[] | null>(() => readEnabledModels())
  const [windows, setWindows] = useState<Record<string, number>>({})
  const [levels, setLevels] = useState<Record<string, string[]>>({})
  const [catalogStatus, setCatalogStatus] = useState<'pending' | 'ready' | 'failed'>('pending')
  const [picker, setPicker] = useState<ModelPickerState>(null)
  const [pluginConfig, setPluginConfig] = useState<PluginConfigState | null>(null)
  const hostRef = useRef(host)
  hostRef.current = host
  const pickerRef = useRef<ModelPickerState>(picker)
  pickerRef.current = picker
  const pluginRef = useRef(pluginConfig)
  pluginRef.current = pluginConfig
  const enabledRef = useRef(enabled)
  enabledRef.current = enabled
  const thinkingRef = useRef(thinking)
  thinkingRef.current = thinking
  const modelRef = useRef(modelName)
  modelRef.current = modelName
  const windowsRef = useRef(windows)
  windowsRef.current = windows
  const levelsRef = useRef(levels)
  levelsRef.current = levels
  const serverDefaultsRef = useRef({
    model: '',
    thinking: 'none',
    contextTokens: 0,
    reasoningLevels: [] as string[],
  })
  const picked = useRef(false)
  const listing = useRef(false)
  const openGen = useRef(0)

  function levelsFor(model: string): readonly string[] {
    return levelsRef.current[model] ?? serverDefaultsRef.current.reasoningLevels
  }

  function rememberCatalog(list: ModelList): void {
    const nextWindows: Record<string, number> = {}
    const nextLevels: Record<string, string[]> = {}
    for (const detail of list.details) {
      if (!detail.id) continue
      if (detail.contextTokens > 0) nextWindows[detail.id] = detail.contextTokens
      if (detail.reasoningLevels.length > 0) {
        nextLevels[detail.id] = [...detail.reasoningLevels]
      }
    }
    windowsRef.current = nextWindows
    levelsRef.current = nextLevels
    setWindows(nextWindows)
    setLevels(nextLevels)
    setCatalogStatus('ready')
  }

  async function loadCatalog(): Promise<void> {
    setCatalogStatus('pending')
    try {
      const list = await listModels(url)
      rememberCatalog(list)
    } catch {
      setCatalogStatus('failed')
    }
  }

  useEffect(() => {
    if (!busy) return
    openGen.current += 1
    setPicker(null)
    setPluginConfig(null)
  }, [busy])

  function setServerDefaults(server: ServerInfo): void {
    serverDefaultsRef.current = {
      model: server.model,
      thinking: server.thinking.trim() || 'none',
      contextTokens: server.contextTokens > 0 ? server.contextTokens : 0,
      reasoningLevels: [...server.reasoningLevels],
    }
    if (server.contextTokens > 0 && server.model) {
      windowsRef.current = { ...windowsRef.current, [server.model]: server.contextTokens }
      setWindows(windowsRef.current)
    }
    if (server.reasoningLevels.length > 0 && server.model) {
      levelsRef.current = {
        ...levelsRef.current,
        [server.model]: [...server.reasoningLevels],
      }
      setLevels(levelsRef.current)
    }
  }

  async function restoreBootstrap(
    server: ServerInfo,
    saved: Selection | null,
    isAlive: () => boolean,
  ): Promise<void> {
    if (picked.current) {
      const model = keptModel(modelRef.current, saved?.model, server.model)
      if (model && model !== server.model) {
        const ack = await setModel(url, conversationIdRef.current, model)
        if (!isAlive()) return
        if (ack.accepted) {
          modelRef.current = model
          setModelName(model)
        }
      } else if (!modelRef.current && model) {
        modelRef.current = model
        setModelName(model)
      }
      return
    }
    let model = server.model
    let nextThinking = server.thinking.trim() || 'none'
    try {
      if (saved?.model && saved.model !== model) {
        const ack = await setModel(url, conversationIdRef.current, saved.model)
        if (!isAlive() || picked.current) return
        if (ack.accepted) model = saved.model
      }
      const level = reasoningForModel(levelsFor(model), saved?.thinking ?? nextThinking)
      if (saved && level !== nextThinking) {
        const ack = await setThinking(url, conversationIdRef.current, level)
        if (!isAlive() || picked.current) return
        if (ack.accepted) nextThinking = level
      }
    } catch {
      if (isAlive()) hostRef.current.onError('model choice not restored')
    }
    if (!isAlive() || picked.current) return
    modelRef.current = model
    thinkingRef.current = nextThinking
    setModelName(model)
    setThinkingName(nextThinking)
  }

  function onConversationSelected(snapshot: ConversationSnapshot | null): void {
    const settings = snapshotSettings(snapshot)
    const model = readSelection()?.model ?? settings?.model ?? serverDefaultsRef.current.model
    const level = settings?.thinking ?? serverDefaultsRef.current.thinking
    modelRef.current = model
    thinkingRef.current = level
    setModelName(model)
    setThinkingName(level)
  }

  function selectionForTurn(
    selected: boolean,
    snapshot: ConversationSnapshot | null,
  ): TurnModelSelection {
    const settings = snapshotSettings(snapshot)
    return {
      model: selected ? modelRef.current : (settings?.model ?? serverDefaultsRef.current.model),
      thinking: selected
        ? thinkingRef.current
        : (settings?.thinking ?? serverDefaultsRef.current.thinking),
    }
  }

  function turnChoice(
    server: ServerInfo,
    requested: TurnModelSelection,
    selected: boolean,
  ): TurnModelSelection {
    const saved = readSelection()
    const model = keptModel(requested.model, selected ? saved?.model : undefined, server.model)
    const level =
      requested.thinking || (selected ? saved?.thinking : undefined) || server.thinking || 'none'
    return choiceToSend(
      { model, thinking: level },
      { model: server.model, thinking: server.thinking },
    )
  }

  function closePicker(): void {
    openGen.current += 1
    setPicker(null)
  }

  function remember(model: string, nextThinking: string): void {
    try {
      writeSelection({ model, thinking: nextThinking })
    } catch {
      hostRef.current.onError('model choice not saved')
    }
  }

  function chooseModel(id: string): void {
    picked.current = true
    closePicker()
    void setModel(url, conversationIdRef.current, id)
      .then((ack) => {
        if (!ack.accepted) {
          hostRef.current.onError(plain(ack.error || 'model rejected'))
          return
        }
        modelRef.current = id
        setModelName(id)
        const level = reasoningForModel(levelsFor(id), thinkingRef.current)
        if (level === thinkingRef.current) remember(id, level)
        else applyThinking(level)
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'model rejected'
        hostRef.current.onError(message)
      })
  }

  function applyThinking(level: string): void {
    picked.current = true
    const model = keptModel(modelRef.current, readSelection()?.model, '')
    void (async () => {
      try {
        if (model) {
          const modelAck = await setModel(url, conversationIdRef.current, model)
          if (!modelAck.accepted) {
            hostRef.current.onError(plain(modelAck.error || 'model rejected'))
            return
          }
          modelRef.current = model
          setModelName(model)
        }
        const ack = await setThinking(url, conversationIdRef.current, level)
        if (!ack.accepted) {
          if (model) remember(model, thinkingRef.current)
          hostRef.current.onError(plain(ack.error || 'thinking rejected'))
          return
        }
        thinkingRef.current = level
        setThinkingName(level)
        if (model) remember(model, level)
      } catch (err: unknown) {
        const message = err instanceof ClientError ? err.message : 'thinking rejected'
        hostRef.current.onError(message)
      }
    })()
  }

  function openCommands(): void {
    if (pickerRef.current) return
    setPluginConfig(null)
    setPicker({ page: 'commands' })
  }

  function closePluginSettings(): void {
    openGen.current += 1
    setPluginConfig(null)
  }

  function openPluginSettings(initialPage: 'plugins' | 'core' = 'plugins'): void {
    if (listing.current) return
    const gen = openGen.current
    listing.current = true
    void Promise.all([fetchConfig(url), listModels(url).catch(() => null)])
      .then(async ([view, catalog]) => {
        if (gen !== openGen.current) return
        if (catalog) rememberCatalog(catalog)
        const dispatcherEnabled = view.plugins.some(
          (plugin) => plugin.id === 'dispatcher' && plugin.enabled,
        )
        const schedules = dispatcherEnabled ? await listSchedules(url) : []
        if (gen !== openGen.current) return
        setPicker(null)
        const models: ModelChoice[] = (catalog?.details ?? []).map((detail) => ({
          id: detail.id,
          embedding: detail.embedding,
        }))
        if (models.length === 0 && catalog) {
          for (const id of catalog.models) models.push({ id })
        }
        setPluginConfig({ view, models, schedules, initialPage })
      })
      .catch((err: unknown) => {
        const message = err instanceof ClientError ? err.message : 'plugin settings failed'
        hostRef.current.onError(message)
      })
      .finally(() => {
        listing.current = false
      })
  }

  async function savePluginSetting(
    pluginId: string,
    key: string,
    value: SettingValue,
  ): Promise<void> {
    const result = await updatePluginSetting(url, pluginId, key, value)
    if (!result.saved || !result.restartRequired) throw new Error('setting save failed')
    const view = await fetchConfig(url)
    setPluginConfig((current) => (current ? { ...current, view } : null))
  }

  async function savePluginEnabled(pluginId: string, enabled: boolean): Promise<void> {
    const result = await updatePluginEnabled(url, pluginId, enabled)
    if (!result.saved || !result.restartRequired) throw new Error('plugin update failed')
    const view = await fetchConfig(url)
    const dispatcherOn = view.plugins.some((plugin) => plugin.id === 'dispatcher' && plugin.enabled)
    const schedules =
      pluginId === 'dispatcher' && dispatcherOn
        ? await listSchedules(url)
        : pluginId === 'dispatcher'
          ? []
          : null
    setPluginConfig((current) =>
      current ? { ...current, view, schedules: schedules ?? current.schedules } : null,
    )
  }

  async function saveCoreConfig(update: CoreConfigPatch): Promise<void> {
    const result = await updateCoreConfig(url, update)
    if (!result.saved || !result.restartRequired) throw new Error('setting save failed')
    const view = await fetchConfig(url)
    setPluginConfig((current) => (current ? { ...current, view } : null))
  }

  async function changeSchedule(id: string, action: ScheduleAction): Promise<void> {
    await updateSchedule(url, id, action)
    const schedules = await listSchedules(url)
    setPluginConfig((current) => (current ? { ...current, schedules } : null))
  }

  function openModels(fromCommands: boolean): void {
    if (hostRef.current.isBusy() || listing.current) return
    if (!fromCommands && pickerRef.current) return
    const gen = openGen.current
    listing.current = true
    void listModels(url)
      .then((list) => {
        if (gen !== openGen.current || hostRef.current.isBusy()) return
        rememberCatalog(list)
        const models = availableModels(list.models, enabledRef.current)
        if (models.length === 0) {
          hostRef.current.onError('no models')
          return
        }
        setPicker({ page: 'models', models, fromCommands })
      })
      .catch((err: unknown) => {
        if (gen !== openGen.current) return
        const message = err instanceof ClientError ? err.message : 'model list failed'
        hostRef.current.onError(message)
      })
      .finally(() => {
        listing.current = false
      })
  }

  function openEnabled(): void {
    if (hostRef.current.isBusy() || listing.current) return
    const gen = openGen.current
    listing.current = true
    void listModels(url)
      .then((list) => {
        if (gen !== openGen.current || hostRef.current.isBusy()) return
        rememberCatalog(list)
        if (list.models.length === 0) {
          hostRef.current.onError('no models')
          return
        }
        setPicker({ page: 'enabled', models: list.models })
      })
      .catch((err: unknown) => {
        if (gen !== openGen.current) return
        const message = err instanceof ClientError ? err.message : 'model list failed'
        hostRef.current.onError(message)
      })
      .finally(() => {
        listing.current = false
      })
  }

  function openReasoning(): void {
    if (hostRef.current.isBusy()) return
    setPicker({ page: 'reasoning' })
  }

  function toggleModel(id: string): void {
    const catalog = pickerRef.current?.page === 'enabled' ? pickerRef.current.models : []
    const next = toggleEnabled(catalog, enabledRef.current, id)
    enabledRef.current = next
    setEnabled(next)
    try {
      writeEnabledModels(next)
    } catch {
      hostRef.current.onError('enabled models not saved')
    }
  }

  const contextTokens =
    windows[modelName] ??
    (serverDefaultsRef.current.model === modelName && serverDefaultsRef.current.contextTokens > 0
      ? serverDefaultsRef.current.contextTokens
      : null)
  const reasoningLevels = levels[modelName] ?? serverDefaultsRef.current.reasoningLevels

  return {
    modelName,
    thinking,
    enabled,
    contextTokens,
    reasoningLevels,
    catalogStatus,
    picker,
    pluginConfig,
    isPickerOpen: () => pickerRef.current !== null,
    isPluginOpen: () => pluginRef.current !== null,
    captureBootstrapSelection: readSelection,
    setServerDefaults,
    loadCatalog,
    restoreBootstrap,
    onConversationSelected,
    selectionForTurn,
    turnChoice,
    acceptTurnModel: (model) => {
      modelRef.current = model
      setModelName(model)
    },
    acceptTurnThinking: (level) => {
      thinkingRef.current = level
      setThinkingName(level)
    },
    openCommands,
    openPluginSettings,
    closePluginSettings,
    savePluginSetting,
    saveCoreConfig,
    savePluginEnabled,
    changeSchedule,
    openModels,
    openEnabled,
    openReasoning,
    closePicker,
    backToCommands: () => setPicker({ page: 'commands' }),
    chooseModel,
    applyThinking,
    toggleModel,
  }
}

function snapshotSettings(snapshot: ConversationSnapshot | null): {
  model?: string
  thinking?: string
} | null {
  if (!snapshot) return null
  const settings: { model?: string; thinking?: string } = {}
  for (const entry of snapshot.transcript?.entries ?? []) {
    if (entry.body.case === 'modelChange') settings.model = entry.body.value.model
    if (entry.body.case === 'thinkingChange') {
      settings.thinking = entry.body.value.thinkingLevel
    }
  }
  return settings
}
