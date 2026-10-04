import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useEffect, useMemo, useState } from 'react'
import {
  parseSettingDraft,
  type SettingValue,
  settingChoices,
  settingDisplay,
  settingSource,
  settingValue,
  toggledValue,
} from '../../features/plugins/settings'
import {
  type ConfigView,
  type PluginConfigDescriptor,
  type PluginSettingDescriptor,
  PluginSettingType,
} from '../../gen/harn_pb'
import { theme } from '../../rendering/theme'

type Page =
  | { kind: 'plugins' }
  | { kind: 'settings'; pluginId: string }
  | { kind: 'choices'; pluginId: string; settingKey: string }
  | { kind: 'edit'; pluginId: string; settingKey: string }

export function PluginSettings({
  view,
  models,
  onClose,
  onSave,
}: {
  view: ConfigView
  models: readonly string[]
  onClose: () => void
  onSave: (pluginId: string, key: string, value: SettingValue) => Promise<void>
}) {
  const dimensions = useTerminalDimensions()
  const plugins = useMemo(() => view.plugins.filter((plugin) => plugin.settings.length > 0), [view])
  const [page, setPage] = useState<Page>({ kind: 'plugins' })
  const [selected, setSelected] = useState(0)
  const [draft, setDraft] = useState('')
  const [message, setMessage] = useState('')
  const [saving, setSaving] = useState(false)
  const plugin =
    page.kind === 'plugins' ? undefined : plugins.find((item) => item.id === page.pluginId)
  const setting =
    page.kind === 'choices' || page.kind === 'edit'
      ? plugin?.settings.find((item) => item.key === page.settingKey)
      : undefined
  const choices = setting ? settingChoices(setting, models) : []
  const items =
    page.kind === 'plugins'
      ? plugins
      : page.kind === 'settings'
        ? (plugin?.settings ?? [])
        : page.kind === 'choices'
          ? choices
          : []
  const active = clamp(selected, items.length)

  useEffect(() => {
    setSelected(0)
  }, [page])

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      if (page.kind === 'plugins') onClose()
      else if (page.kind === 'settings') setPage({ kind: 'plugins' })
      else setPage({ kind: 'settings', pluginId: page.pluginId })
      return
    }
    if (page.kind === 'edit' || saving) return
    if (key.name === 'up' || key.name === 'down') {
      key.preventDefault()
      setSelected((index) => clamp(index + (key.name === 'up' ? -1 : 1), items.length))
      return
    }
    if (key.name === 'return' || key.name === 'enter' || key.name === 'linefeed') {
      key.preventDefault()
      choose()
    }
  })

  function choose(): void {
    if (page.kind === 'plugins') {
      const selectedPlugin = plugins[active]
      if (selectedPlugin) setPage({ kind: 'settings', pluginId: selectedPlugin.id })
      return
    }
    if (page.kind === 'settings') {
      const selectedSetting = plugin?.settings[active]
      if (!selectedSetting) return
      if (selectedSetting.type === PluginSettingType.BOOLEAN) {
        const value = toggledValue(selectedSetting)
        if (value) void save(selectedSetting, value)
      } else if (
        selectedSetting.type === PluginSettingType.CHOICE ||
        selectedSetting.type === PluginSettingType.MODEL
      ) {
        const selectedChoices = settingChoices(selectedSetting, models)
        if (selectedSetting.type === PluginSettingType.MODEL && selectedChoices.length === 0) {
          setMessage('Model catalog unavailable.')
          return
        }
        const current = settingValue(selectedSetting)
        const choiceIndex = current.case === 'text' ? selectedChoices.indexOf(current.value) : -1
        setSelected(Math.max(0, choiceIndex))
        setPage({
          kind: 'choices',
          pluginId: page.pluginId,
          settingKey: selectedSetting.key,
        })
      } else {
        const current = settingValue(selectedSetting)
        setDraft(current.case === 'integer' || current.case === 'text' ? String(current.value) : '')
        setPage({ kind: 'edit', pluginId: page.pluginId, settingKey: selectedSetting.key })
      }
      return
    }
    if (page.kind === 'choices' && setting) {
      const choice = choices[active]
      if (choice !== undefined) void save(setting, { case: 'text', value: choice })
    }
  }

  async function submitDraft(): Promise<void> {
    if (!setting) return
    const value = parseSettingDraft(setting, draft)
    if (typeof value === 'string') {
      setMessage(value)
      return
    }
    await save(setting, value)
  }

  async function save(
    selectedSetting: PluginSettingDescriptor,
    value: SettingValue,
  ): Promise<void> {
    setSaving(true)
    setMessage('')
    try {
      await onSave(plugin?.id ?? '', selectedSetting.key, value)
      setMessage('Saved. Restart Harn to apply this setting.')
      setPage({ kind: 'settings', pluginId: plugin?.id ?? '' })
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Setting save failed.')
    } finally {
      setSaving(false)
    }
  }

  const modalWidth = Math.max(36, Math.min(76, dimensions.width - 2))
  const modalHeight = Math.max(16, Math.min(28, dimensions.height - 2))
  const left = Math.max(0, Math.floor((dimensions.width - modalWidth) / 2))
  const top = Math.max(0, Math.floor((dimensions.height - modalHeight) / 2))
  const title = pageTitle(page, plugin, setting)
  const listHeight = Math.max(3, modalHeight - 5)
  const start = windowStart(active, items.length, listHeight)
  const shown = items.slice(start, start + listHeight)

  return (
    <box
      style={{
        backgroundColor: theme.scrim,
        bottom: 0,
        left: 0,
        position: 'absolute',
        right: 0,
        top: 0,
        zIndex: 11,
      }}
    >
      <box
        style={{
          backgroundColor: theme.surface,
          flexDirection: 'column',
          height: modalHeight,
          left,
          padding: 1,
          position: 'absolute',
          top,
          width: modalWidth,
        }}
      >
        <box style={{ flexDirection: 'row', justifyContent: 'space-between', height: 1 }}>
          <text fg={theme.text}>{title}</text>
          <text fg={theme.textFaint}>esc</text>
        </box>
        {page.kind === 'edit' ? (
          <box style={{ flexDirection: 'column', marginTop: 1 }}>
            <text fg={theme.textMuted}>{setting?.description ?? ''}</text>
            <input
              focused
              value={draft}
              placeholder="Value"
              onInput={setDraft}
              onSubmit={() => void submitDraft()}
              textColor={theme.text}
              cursorColor={theme.paletteSelection}
              backgroundColor={theme.surfaceRaised}
              focusedBackgroundColor={theme.surfaceRaised}
            />
          </box>
        ) : (
          <box style={{ flexDirection: 'column', flexGrow: 1, marginTop: 1 }}>
            {items.length === 0 ? (
              <text fg={theme.textFaint}>No plugin settings</text>
            ) : (
              shown.map((item, index) => {
                const marked = start + index === active
                const row = rowText(page, item)
                return (
                  <box
                    key={row.key}
                    style={{
                      backgroundColor: marked ? theme.paletteSelection : theme.surface,
                      flexDirection: 'row',
                      height: 1,
                      justifyContent: 'space-between',
                      paddingLeft: 1,
                      paddingRight: 1,
                    }}
                  >
                    <text fg={marked ? theme.paletteSelectionText : theme.text}>{row.label}</text>
                    <text fg={marked ? theme.paletteSelectionText : theme.textFaint}>
                      {row.detail}
                    </text>
                  </box>
                )
              })
            )}
          </box>
        )}
        <text
          fg={
            message.includes('failed') || message.startsWith('Enter')
              ? theme.error
              : theme.textMuted
          }
        >
          {saving ? 'Saving…' : message}
        </text>
      </box>
    </box>
  )
}

function pageTitle(
  page: Page,
  plugin?: PluginConfigDescriptor,
  setting?: PluginSettingDescriptor,
): string {
  if (page.kind === 'plugins') return 'Plugin settings'
  if (page.kind === 'settings') return plugin?.id ?? 'Plugin settings'
  return setting?.label ?? 'Edit setting'
}

function rowText(
  page: Page,
  item: PluginConfigDescriptor | PluginSettingDescriptor | string,
): { key: string; label: string; detail: string } {
  if (page.kind === 'plugins' && typeof item !== 'string' && 'settings' in item) {
    return { key: item.id, label: item.id, detail: item.enabled ? 'enabled' : 'disabled' }
  }
  if (page.kind === 'settings' && typeof item !== 'string' && 'key' in item) {
    return {
      key: item.key,
      label: item.label,
      detail: `${settingDisplay(item)} · ${settingSource(item)}`,
    }
  }
  const value = String(item)
  return { key: value, label: value, detail: '' }
}

function clamp(index: number, length: number): number {
  if (length <= 0) return 0
  return ((index % length) + length) % length
}

function windowStart(active: number, length: number, height: number): number {
  if (length <= height) return 0
  return Math.min(length - height, Math.max(0, active - Math.floor(height / 2)))
}
