import {
  PluginModelCapability,
  type PluginSettingDescriptor,
  PluginSettingSource,
  PluginSettingType,
  type PluginSettingValue,
} from '../../gen/harn_pb'

export type SettingValue = PluginSettingValue['value']

export function settingChoices(
  setting: PluginSettingDescriptor,
  models: readonly string[],
): string[] {
  if (setting.type !== PluginSettingType.MODEL) return [...setting.choices]
  const requiresEmbedding = setting.modelCapability === PluginModelCapability.EMBEDDING
  const prefix = setting.modelProvider ? `${setting.modelProvider}:` : ''
  return models.filter((model) => {
    if (!isStandardModelReference(model)) return false
    const embedding = isEmbeddingModel(model)
    return (
      embedding === requiresEmbedding &&
      (!prefix || (model.startsWith(prefix) && model.length > prefix.length))
    )
  })
}

function isStandardModelReference(model: string): boolean {
  const separator = model.indexOf(':')
  if (separator <= 0) return false
  const providerModel = model.slice(separator + 1)
  return providerModel.length > 0 && !providerModel.includes(':') && !providerModel.includes('*')
}

function isEmbeddingModel(model: string): boolean {
  const separator = model.indexOf(':')
  if (separator <= 0) return false
  const providerModel = model.slice(separator + 1).toLowerCase()
  return (
    providerModel.startsWith('embedding-') ||
    providerModel.includes('-embedding-') ||
    providerModel.endsWith('-embedding')
  )
}

export function settingValue(setting: PluginSettingDescriptor): SettingValue {
  return setting.value?.value ?? { case: undefined }
}

export function settingDisplay(setting: PluginSettingDescriptor): string {
  const value = settingValue(setting)
  if (value.case === 'boolean') return value.value ? 'on' : 'off'
  if (value.case === 'integer') return String(value.value)
  if (value.case === 'text') return value.value || '(empty)'
  return '(unset)'
}

export function settingSource(setting: PluginSettingDescriptor): string {
  if (setting.source === PluginSettingSource.FILE) return 'file'
  if (setting.source === PluginSettingSource.ENVIRONMENT) return 'environment'
  return 'default'
}

export function toggledValue(setting: PluginSettingDescriptor): SettingValue | null {
  const value = settingValue(setting)
  if (setting.type !== PluginSettingType.BOOLEAN || value.case !== 'boolean') return null
  return { case: 'boolean', value: !value.value }
}

export function parseSettingDraft(
  setting: PluginSettingDescriptor,
  draft: string,
): SettingValue | string {
  if (setting.type === PluginSettingType.INTEGER) {
    if (!/^-?\d+$/.test(draft.trim())) return 'Enter a whole number.'
    const value = BigInt(draft.trim())
    if (value < setting.minimum || value > setting.maximum) {
      return `Use ${setting.minimum} through ${setting.maximum}.`
    }
    return { case: 'integer', value }
  }
  if (setting.type === PluginSettingType.CHOICE) {
    if (!setting.choices.includes(draft)) return 'Select one listed value.'
    return { case: 'text', value: draft }
  }
  if (setting.type === PluginSettingType.TEXT) {
    if (!setting.allowEmpty && draft.length === 0) return 'Enter a value.'
    if (new TextEncoder().encode(draft).byteLength > Number(setting.maxBytes)) {
      return `Use at most ${setting.maxBytes} bytes.`
    }
    return { case: 'text', value: draft }
  }
  return 'This setting cannot be edited as text.'
}
