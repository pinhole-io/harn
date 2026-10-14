import { expect, test } from 'bun:test'
import { create } from '@bufbuild/protobuf'

import {
  PluginModelCapability,
  PluginSettingDescriptorSchema,
  PluginSettingSource,
  PluginSettingType,
  PluginSettingValueSchema,
} from '../../gen/harn_pb'
import {
  parseSettingDraft,
  settingChoices,
  settingDisplay,
  settingSource,
  toggledValue,
} from './settings'

test('boolean settings toggle and show their source', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'enabled',
    label: 'Enabled',
    type: PluginSettingType.BOOLEAN,
    source: PluginSettingSource.FILE,
    value: create(PluginSettingValueSchema, {
      value: { case: 'boolean', value: true },
    }),
  })

  expect(settingDisplay(setting)).toBe('on')
  expect(settingSource(setting)).toBe('file')
  expect(toggledValue(setting)).toEqual({ case: 'boolean', value: false })
})

test('integer drafts enforce the server range', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'limit',
    label: 'Limit',
    type: PluginSettingType.INTEGER,
    minimum: 1n,
    maximum: 10n,
    value: create(PluginSettingValueSchema, {
      value: { case: 'integer', value: 4n },
    }),
  })

  expect(parseSettingDraft(setting, '8')).toEqual({ case: 'integer', value: 8n })
  expect(parseSettingDraft(setting, '0')).toBe('Use 1 through 10.')
  expect(parseSettingDraft(setting, 'many')).toBe('Enter a whole number.')
})

test('choice drafts reject values outside the descriptor', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'mode',
    label: 'Mode',
    type: PluginSettingType.CHOICE,
    choices: ['one', 'two'],
  })

  expect(parseSettingDraft(setting, 'two')).toEqual({ case: 'text', value: 'two' })
  expect(parseSettingDraft(setting, 'three')).toBe('Select one listed value.')
})

test('model settings use gateway choices for their provider', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'model',
    label: 'Model',
    type: PluginSettingType.MODEL,
    modelProvider: 'openai',
  })

  expect(
    settingChoices(setting, [
      { id: 'openai:gpt-one' },
      { id: 'anthropic:claude' },
      { id: 'openai:gpt-two' },
      { id: 'openai:text-embedding-3-small', embedding: true },
      { id: 'openai:embedding:text-embedding-3-small' },
      { id: 'openai:' },
    ]),
  ).toEqual(['openai:gpt-one', 'openai:gpt-two'])
})

test('model settings without a provider use the full gateway catalog', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'model',
    label: 'Model',
    type: PluginSettingType.MODEL,
  })
  const models = [
    { id: 'openai:gpt-one' },
    { id: 'deepseek:deepseek-chat' },
    { id: 'openai:text-embedding-3-small', embedding: true },
    { id: 'openai:embedding:text-embedding-3-small' },
  ]

  expect(settingChoices(setting, models)).toEqual(['openai:gpt-one', 'deepseek:deepseek-chat'])
})

test('embedding settings use the published embedding flag', () => {
  const setting = create(PluginSettingDescriptorSchema, {
    key: 'embedding_model',
    label: 'Embedding model',
    type: PluginSettingType.MODEL,
    modelProvider: 'openai',
    modelCapability: PluginModelCapability.EMBEDDING,
  })
  const models = [
    { id: 'openai:gpt-one' },
    { id: 'openai:text-embedding-3-small', embedding: true },
    { id: 'openai:embedding:text-embedding-3-small' },
    { id: 'openai:embedding:' },
    { id: 'openai:embedding:*' },
    { id: 'openrouter:embedding:text-embedding-3-small' },
  ]

  expect(settingChoices(setting, models)).toEqual(['openai:text-embedding-3-small'])
})
