import { useKeyboard, useTerminalDimensions } from '@opentui/react'
import { useMemo, useState } from 'react'
import {
  COORDINATION_CHOICES,
  CORE_NUMBERS,
  type CoreConfigPatch,
  type CoreNumberSpec,
  coreCoordination,
  coreDelegatesClient,
  coreNumber,
  coreNumberPatch,
  coreNumberSpec,
  parseCoreNumber,
} from '../../features/plugins/coreSettings'
import {
  type DispatchSchedule,
  type ScheduleAction,
  scheduleActionLabel,
  scheduleActions,
  scheduleDetail,
} from '../../features/plugins/schedules'
import {
  type ModelChoice,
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
import { sanitizeTerminalText } from '../../rendering/terminalText'
import { theme } from '../../rendering/theme'
import {
  calculateModalLayout,
  ModalBody,
  ModalFooter,
  ModalHeader,
  ModalShell,
  modalBodyRows,
} from './ModalShell'

type Page =
  | { kind: 'plugins' }
  | { kind: 'core' }
  | { kind: 'confirm-skip-approvals' }
  | { kind: 'confirm-shell-host' }
  | { kind: 'confirm-delegate-off' }
  | { kind: 'confirm-orchestrate' }
  | { kind: 'core-choices' }
  | { kind: 'core-edit'; key: string }
  | { kind: 'settings'; pluginId: string }
  | { kind: 'schedules'; pluginId: string }
  | { kind: 'schedule'; pluginId: string; scheduleId: string }
  | { kind: 'confirm-cancel'; pluginId: string; scheduleId: string }
  | { kind: 'choices'; pluginId: string; settingKey: string }
  | { kind: 'edit'; pluginId: string; settingKey: string }

type ListItem = PluginConfigDescriptor | PluginSettingDescriptor | DispatchSchedule | string

const CORE = 'core'
const CORE_DESCRIPTION = 'Server settings for approvals, the shell, coordination, and limits.'
const PLUGIN_ENABLED = 'plugin-enabled'
const SKIP_APPROVALS = 'skip_approvals'
const SHELL_HOST = 'shell_host'
const DELEGATE_CLIENT = 'delegate_client_capabilities'
const COORDINATION = 'coordination'
const CORE_ITEMS = [
  SKIP_APPROVALS,
  SHELL_HOST,
  DELEGATE_CLIENT,
  COORDINATION,
  ...CORE_NUMBERS.map((item) => item.key),
]
const SKIP_APPROVALS_WARNING =
  'Every tool call runs without a prompt and ignores deny rules. The sandbox and path limits still apply.'
const SHELL_HOST_WARNING =
  'Shell commands run as your user with your environment. A destructive command asks unless skip tool approvals is on.'
const DELEGATE_OFF_WARNING =
  'Editor file, terminal, and MCP calls run outside bubblewrap. Turning this off keeps those tools in bubblewrap. Restart Harn after you save.'

export function PluginSettings({
  view,
  models,
  schedules,
  initialPage = 'plugins',
  onClose,
  onSave,
  onSaveCore,
  onTogglePlugin,
  onScheduleAction,
}: {
  view: ConfigView
  models: readonly ModelChoice[]
  schedules: readonly DispatchSchedule[]
  initialPage?: 'plugins' | 'core'
  onClose: () => void
  onSave: (pluginId: string, key: string, value: SettingValue) => Promise<void>
  onSaveCore: (update: CoreConfigPatch) => Promise<void>
  onTogglePlugin: (pluginId: string, enabled: boolean) => Promise<void>
  onScheduleAction: (id: string, action: ScheduleAction) => Promise<void>
}) {
  const dimensions = useTerminalDimensions()
  const plugins = useMemo(() => view.plugins, [view])
  const topItems: readonly ListItem[] = useMemo(() => [CORE, ...plugins], [plugins])
  const skipApprovals = view.core?.skipApprovals ?? false
  const shellHost = view.core?.shellHost ?? false
  const delegatesClient = coreDelegatesClient(view)
  const coordination = coreCoordination(view)
  const [page, setPage] = useState<Page>({ kind: initialPage })
  const [selected, setSelected] = useState(0)
  function openPage(next: Page, index = 0): void {
    setPage(next)
    setSelected(index)
  }
  const [draft, setDraft] = useState('')
  const [message, setMessage] = useState('')
  const [saving, setSaving] = useState(false)
  const plugin = 'pluginId' in page ? plugins.find((item) => item.id === page.pluginId) : undefined
  const setting =
    page.kind === 'choices' || page.kind === 'edit'
      ? plugin?.settings.find((item) => item.key === page.settingKey)
      : undefined
  const schedule =
    page.kind === 'schedule' || page.kind === 'confirm-cancel'
      ? schedules.find((item) => item.id === page.scheduleId)
      : undefined
  const choices = setting ? settingChoices(setting, models) : []
  const items: readonly ListItem[] = (() => {
    if (page.kind === 'plugins') return topItems
    if (page.kind === 'core') return CORE_ITEMS
    if (page.kind === 'core-choices') return [...COORDINATION_CHOICES]
    if (
      page.kind === 'confirm-skip-approvals' ||
      page.kind === 'confirm-shell-host' ||
      page.kind === 'confirm-delegate-off' ||
      page.kind === 'confirm-orchestrate'
    ) {
      return ['confirm']
    }
    if (page.kind === 'settings') return [PLUGIN_ENABLED, ...(plugin?.settings ?? [])]
    if (page.kind === 'schedules') return [PLUGIN_ENABLED, ...schedules]
    if (page.kind === 'schedule') return schedule ? scheduleActions(schedule) : []
    if (page.kind === 'confirm-cancel') return ['confirm']
    if (page.kind === 'choices') return choices
    return []
  })()
  const active = clamp(selected, items.length)

  useKeyboard((key) => {
    if (key.eventType === 'release') return
    if (key.name === 'escape' || key.name === 'esc') {
      key.preventDefault()
      if (page.kind === 'plugins') onClose()
      else if (page.kind === 'core' || page.kind === 'settings' || page.kind === 'schedules') {
        openPage({ kind: 'plugins' })
      } else if (
        page.kind === 'confirm-skip-approvals' ||
        page.kind === 'confirm-shell-host' ||
        page.kind === 'confirm-delegate-off' ||
        page.kind === 'confirm-orchestrate' ||
        page.kind === 'core-choices' ||
        page.kind === 'core-edit'
      ) {
        openPage({ kind: 'core' })
      } else if (page.kind === 'schedule') {
        openPage({ kind: 'schedules', pluginId: page.pluginId })
      } else if (page.kind === 'confirm-cancel') {
        openPage({ kind: 'schedule', pluginId: page.pluginId, scheduleId: page.scheduleId })
      } else {
        openPage({ kind: 'settings', pluginId: page.pluginId })
      }
      setMessage('')
      return
    }
    if (page.kind === 'edit' || page.kind === 'core-edit' || saving) return
    if (key.name === 'space' && page.kind === 'plugins') {
      key.preventDefault()
      const selectedItem = topItems[active]
      if (selectedItem && typeof selectedItem !== 'string' && 'settings' in selectedItem) {
        void togglePlugin(selectedItem)
      }
      return
    }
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
      const selectedItem = topItems[active]
      if (selectedItem === CORE) {
        setMessage('')
        openPage({ kind: 'core' })
        return
      }
      const selectedPlugin = plugins.find((item) => item === selectedItem)
      if (!selectedPlugin) return
      if (selectedPlugin.id === 'dispatcher') {
        setMessage(selectedPlugin.enabled ? '' : 'Dispatcher is disabled. Enable it and restart.')
        openPage({ kind: 'schedules', pluginId: selectedPlugin.id })
      } else {
        openPage({ kind: 'settings', pluginId: selectedPlugin.id })
      }
      return
    }
    if (page.kind === 'core') {
      const selectedItem = items[active]
      if (selectedItem === SKIP_APPROVALS) {
        if (skipApprovals) {
          void saveCore({ skipApprovals: false })
        } else {
          setMessage(SKIP_APPROVALS_WARNING)
          openPage({ kind: 'confirm-skip-approvals' })
        }
        return
      }
      if (selectedItem === SHELL_HOST) {
        if (shellHost) {
          void saveCore({ shellHost: false })
        } else {
          setMessage(SHELL_HOST_WARNING)
          openPage({ kind: 'confirm-shell-host' })
        }
        return
      }
      if (selectedItem === DELEGATE_CLIENT) {
        if (delegatesClient) {
          setMessage(DELEGATE_OFF_WARNING)
          openPage({ kind: 'confirm-delegate-off' })
        } else {
          void saveCore({ delegateClientCapabilities: true })
        }
        return
      }
      if (selectedItem === COORDINATION) {
        const choiceIndex = COORDINATION_CHOICES.indexOf(
          coordination === 'orchestrate' ? 'orchestrate' : 'single',
        )
        openPage({ kind: 'core-choices' }, Math.max(0, choiceIndex))
        return
      }
      const spec = typeof selectedItem === 'string' ? coreNumberSpec(selectedItem) : undefined
      if (spec) {
        setDraft(String(coreNumber(view, spec)))
        openPage({ kind: 'core-edit', key: spec.key })
      }
      return
    }
    if (page.kind === 'confirm-skip-approvals') {
      void saveCore({ skipApprovals: true })
      return
    }
    if (page.kind === 'confirm-shell-host') {
      void saveCore({ shellHost: true })
      return
    }
    if (page.kind === 'confirm-delegate-off') {
      void saveCore({ delegateClientCapabilities: false })
      return
    }
    if (page.kind === 'confirm-orchestrate') {
      void saveCore({ coordination: 'orchestrate' })
      return
    }
    if (page.kind === 'core-choices') {
      const choice = COORDINATION_CHOICES[active]
      if (!choice) return
      if (choice === 'orchestrate') {
        setMessage(
          'The lead only delegates. It does not read, edit, search, or run commands. Restart Harn after you save.',
        )
        openPage({ kind: 'confirm-orchestrate' })
        return
      }
      void saveCore({ coordination: choice })
    }
    if (page.kind === 'schedules') {
      const selectedItem = items[active]
      if (selectedItem === PLUGIN_ENABLED) {
        if (plugin) void togglePlugin(plugin)
        return
      }
      if (typeof selectedItem !== 'string' && selectedItem && 'status' in selectedItem) {
        setMessage('')
        openPage({
          kind: 'schedule',
          pluginId: page.pluginId,
          scheduleId: selectedItem.id,
        })
      }
      return
    }
    if (page.kind === 'schedule' && schedule) {
      const action = scheduleActions(schedule)[active]
      if (!action) return
      if (action === 'cancel') {
        setMessage('Future runs stop. An active conversation continues.')
        openPage({
          kind: 'confirm-cancel',
          pluginId: page.pluginId,
          scheduleId: schedule.id,
        })
      } else {
        void changeSchedule(schedule.id, action)
      }
      return
    }
    if (page.kind === 'confirm-cancel' && schedule) {
      void changeSchedule(schedule.id, 'cancel')
      return
    }
    if (page.kind === 'settings') {
      const selectedItem = items[active]
      if (selectedItem === PLUGIN_ENABLED) {
        if (plugin) void togglePlugin(plugin)
        return
      }
      if (typeof selectedItem === 'string' || !selectedItem || !('key' in selectedItem)) return
      const selectedSetting = selectedItem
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
        openPage(
          {
            kind: 'choices',
            pluginId: page.pluginId,
            settingKey: selectedSetting.key,
          },
          Math.max(0, choiceIndex),
        )
      } else {
        const current = settingValue(selectedSetting)
        setDraft(current.case === 'integer' || current.case === 'text' ? String(current.value) : '')
        openPage({ kind: 'edit', pluginId: page.pluginId, settingKey: selectedSetting.key })
      }
      return
    }
    if (page.kind === 'choices' && setting) {
      const choice = choices[active]
      if (choice !== undefined) void save(setting, { case: 'text', value: choice })
    }
  }

  async function changeSchedule(id: string, action: ScheduleAction): Promise<void> {
    setSaving(true)
    setMessage('')
    try {
      await onScheduleAction(id, action)
      if (action === 'cancel') {
        setMessage('Schedule cancelled.')
        openPage({ kind: 'schedules', pluginId: 'dispatcher' })
      } else {
        setMessage(action === 'pause' ? 'Schedule paused.' : 'Schedule resumed.')
        openPage({ kind: 'schedule', pluginId: 'dispatcher', scheduleId: id })
      }
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Schedule update failed.')
    } finally {
      setSaving(false)
    }
  }

  async function togglePlugin(selectedPlugin: PluginConfigDescriptor): Promise<void> {
    setSaving(true)
    setMessage('')
    try {
      await onTogglePlugin(selectedPlugin.id, !selectedPlugin.enabled)
      setMessage('Saved. Restart Harn to apply this setting.')
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Plugin update failed.')
    } finally {
      setSaving(false)
    }
  }

  async function saveCore(update: CoreConfigPatch): Promise<void> {
    setSaving(true)
    setMessage('')
    try {
      await onSaveCore(update)
      setMessage('Saved. Restart Harn to apply this setting.')
      openPage({ kind: 'core' })
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Setting save failed.')
    } finally {
      setSaving(false)
    }
  }

  async function submitCoreDraft(spec: CoreNumberSpec): Promise<void> {
    const value = parseCoreNumber(spec, draft)
    if (typeof value === 'string') {
      setMessage(value)
      return
    }
    await saveCore(coreNumberPatch(spec, value))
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
      openPage({ kind: 'settings', pluginId: plugin?.id ?? '' })
    } catch (error) {
      setMessage(error instanceof Error ? error.message : 'Setting save failed.')
    } finally {
      setSaving(false)
    }
  }

  const layout = calculateModalLayout(dimensions, {
    preferredWidth: 76,
    preferredHeight: 28,
    minimumWidth: 36,
    minimumHeight: 16,
  })
  const title = pageTitle(page, plugin, setting, schedule)
  const emptyLabel =
    page.kind === 'schedules'
      ? plugin?.enabled
        ? 'No schedules'
        : 'Dispatcher is disabled'
      : 'No plugin settings'
  const listHeight = modalBodyRows(layout, 4)
  const description = selectedDescription(page, topItems, active, plugin)
  const start = windowStart(active, items.length, listHeight)
  const shown = items.slice(start, start + listHeight)
  const footerError = message.includes('failed') || message.startsWith('Enter')

  return (
    <ModalShell layout={layout}>
      <ModalHeader title={sanitizeTerminalText(title)} />
      <box
        style={{
          backgroundColor: theme.surface,
          flexShrink: 0,
          height: 2,
          overflow: 'hidden',
          width: '100%',
        }}
      >
        <text bg={theme.surface} fg={theme.textMuted} wrapMode="word">
          {sanitizeTerminalText(description)}
        </text>
      </box>
      <ModalBody>
        {page.kind === 'edit' || page.kind === 'core-edit' ? (
          <box
            style={{
              flexDirection: 'column',
              flexGrow: 1,
              minHeight: 0,
              overflow: 'hidden',
              width: '100%',
            }}
          >
            <box style={{ flexGrow: 1, minHeight: 0, overflow: 'hidden', width: '100%' }}>
              <text bg={theme.surface} fg={theme.textMuted} wrapMode="word" truncate>
                {sanitizeTerminalText(
                  page.kind === 'core-edit'
                    ? (coreNumberSpec(page.key)?.description ?? '')
                    : (setting?.description ?? ''),
                )}
              </text>
            </box>
            <box
              style={{
                backgroundColor: theme.surfaceRaised,
                flexShrink: 0,
                height: 1,
                overflow: 'hidden',
                width: '100%',
              }}
            >
              <input
                focused
                value={draft}
                placeholder="Value"
                onInput={setDraft}
                onSubmit={() => {
                  if (page.kind === 'core-edit') {
                    const spec = coreNumberSpec(page.key)
                    if (spec) void submitCoreDraft(spec)
                    return
                  }
                  void submitDraft()
                }}
                textColor={theme.text}
                cursorColor={theme.paletteSelection}
                backgroundColor={theme.surfaceRaised}
                focusedBackgroundColor={theme.surfaceRaised}
              />
            </box>
          </box>
        ) : (
          <box
            style={{
              flexDirection: 'column',
              flexGrow: 1,
              minHeight: 0,
              overflow: 'hidden',
              width: '100%',
            }}
          >
            {items.length === 0 ? (
              <text bg={theme.surface} fg={theme.textFaint} wrapMode="none" truncate>
                {sanitizeTerminalText(emptyLabel)}
              </text>
            ) : (
              shown.map((item, index) => {
                const marked = start + index === active
                const row = rowText(
                  page,
                  item,
                  view,
                  skipApprovals,
                  shellHost,
                  delegatesClient,
                  coordination,
                )
                const background = marked ? theme.paletteSelection : theme.surface
                return (
                  <box
                    key={row.key}
                    style={{
                      backgroundColor: background,
                      flexDirection: 'row',
                      flexShrink: 0,
                      height: 1,
                      justifyContent: 'space-between',
                      overflow: 'hidden',
                      paddingLeft: 1,
                      paddingRight: 1,
                      width: '100%',
                    }}
                  >
                    <text
                      bg={background}
                      fg={marked ? theme.paletteSelectionText : theme.text}
                      wrapMode="none"
                      truncate
                      style={{ flexGrow: 1, minWidth: 0 }}
                    >
                      {sanitizeTerminalText(row.label)}
                    </text>
                    <text
                      bg={background}
                      fg={marked ? theme.paletteSelectionText : theme.textFaint}
                      wrapMode="none"
                      truncate
                    >
                      {sanitizeTerminalText(row.detail)}
                    </text>
                  </box>
                )
              })
            )}
          </box>
        )}
      </ModalBody>
      <ModalFooter error={footerError}>
        {saving
          ? 'Saving…'
          : sanitizeTerminalText(message) || (page.kind === 'plugins' ? 'space toggles' : '')}
      </ModalFooter>
    </ModalShell>
  )
}

function pageTitle(
  page: Page,
  plugin?: PluginConfigDescriptor,
  setting?: PluginSettingDescriptor,
  schedule?: DispatchSchedule,
): string {
  if (page.kind === 'plugins') return 'Settings'
  if (page.kind === 'core') return 'Core settings'
  if (page.kind === 'confirm-skip-approvals') return 'Skip tool approvals?'
  if (page.kind === 'confirm-shell-host') return 'Enable host shell?'
  if (page.kind === 'confirm-delegate-off') return 'Turn off editor delegation?'
  if (page.kind === 'confirm-orchestrate') return 'Use orchestrate mode?'
  if (page.kind === 'core-choices') return 'Coordination'
  if (page.kind === 'core-edit') return coreNumberSpec(page.key)?.label ?? 'Edit setting'
  if (page.kind === 'settings') return plugin?.id ?? 'Plugin settings'
  if (page.kind === 'schedules') return 'Dispatcher schedules'
  if (page.kind === 'schedule') return schedule?.name ?? schedule?.id ?? 'Schedule'
  if (page.kind === 'confirm-cancel')
    return `Cancel ${schedule?.name ?? schedule?.id ?? 'schedule'}`
  return setting?.label ?? 'Edit setting'
}

function selectedDescription(
  page: Page,
  topItems: readonly ListItem[],
  active: number,
  plugin?: PluginConfigDescriptor,
): string {
  if ('pluginId' in page) return plugin?.description ?? ''
  if (page.kind === 'plugins') {
    const item = topItems[active]
    if (item && typeof item !== 'string' && 'description' in item) return item.description
  }
  return CORE_DESCRIPTION
}

function pluginEnabled(view: ConfigView, page: Page): boolean {
  if (!('pluginId' in page)) return false
  return view.plugins.some((item) => item.id === page.pluginId && item.enabled)
}

function rowText(
  page: Page,
  item: ListItem,
  view: ConfigView,
  skipApprovals: boolean,
  shellHost: boolean,
  delegatesClient: boolean,
  coordination: string,
): { key: string; label: string; detail: string } {
  if (page.kind === 'plugins' && item === CORE) {
    return { key: CORE, label: CORE, detail: 'server' }
  }
  if (page.kind === 'core') {
    if (item === SHELL_HOST) {
      return {
        key: SHELL_HOST,
        label: 'Host shell',
        detail: shellHost ? 'on · file' : 'off',
      }
    }
    if (item === DELEGATE_CLIENT) {
      return {
        key: DELEGATE_CLIENT,
        label: 'Editor delegation',
        detail: delegatesClient ? 'on · file' : 'off',
      }
    }
    if (item === COORDINATION) {
      return { key: COORDINATION, label: 'Coordination', detail: coordination }
    }
    if (typeof item === 'string') {
      const spec = coreNumberSpec(item)
      if (spec) {
        return { key: spec.key, label: spec.label, detail: String(coreNumber(view, spec)) }
      }
    }
    return {
      key: SKIP_APPROVALS,
      label: 'Skip tool approvals',
      detail: skipApprovals ? 'on · file' : 'off',
    }
  }
  if (page.kind === 'confirm-skip-approvals') {
    return { key: 'confirm', label: 'Turn on: skip tool approvals', detail: '' }
  }
  if (page.kind === 'confirm-shell-host') {
    return { key: 'confirm', label: 'Turn on: host shell', detail: '' }
  }
  if (page.kind === 'confirm-delegate-off') {
    return { key: 'confirm', label: 'Turn off: editor delegation', detail: '' }
  }
  if (page.kind === 'confirm-orchestrate') {
    return { key: 'confirm', label: 'Turn on: orchestrate', detail: '' }
  }
  if (item === PLUGIN_ENABLED && (page.kind === 'settings' || page.kind === 'schedules')) {
    const current = pluginEnabled(view, page)
    return {
      key: PLUGIN_ENABLED,
      label: 'Enabled',
      detail: current ? 'enabled' : 'disabled',
    }
  }
  if (page.kind === 'plugins' && typeof item !== 'string' && 'settings' in item) {
    return { key: item.id, label: item.id, detail: item.enabled ? 'enabled' : 'disabled' }
  }
  if (page.kind === 'schedules' && typeof item !== 'string' && 'status' in item) {
    return {
      key: item.id,
      label: item.name ?? item.id,
      detail: scheduleDetail(item),
    }
  }
  if (page.kind === 'schedule' && typeof item === 'string') {
    const action = item as ScheduleAction
    return { key: action, label: scheduleActionLabel(action), detail: '' }
  }
  if (page.kind === 'confirm-cancel') {
    return { key: 'confirm', label: 'Confirm cancel', detail: '' }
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
