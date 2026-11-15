import { create, fromBinary, toBinary } from '@bufbuild/protobuf'
import type { CoreConfigPatch } from '../features/plugins/coreSettings'
import {
  type DispatchSchedule,
  parseSchedule,
  parseScheduleList,
  type ScheduleAction,
} from '../features/plugins/schedules'
import {
  type ConfigUpdateResult,
  ConfigUpdateResultSchema,
  type ConfigView,
  ConfigViewSchema,
  type ConversationList,
  ConversationListSchema,
  type ConversationRef,
  ConversationRefSchema,
  type ConversationSnapshot,
  ConversationSnapshotSchema,
  ConversationVisibility,
  CoreConfigUpdateSchema,
  CreateConversationSchema,
  type ModelList,
  ModelListSchema,
  type PathList,
  PathListSchema,
  PluginEnableUpdateSchema,
  PluginSettingUpdateSchema,
  type PluginSettingValue,
  PluginSettingValueSchema,
  type ServerInfo,
  ServerInfoSchema,
  type SkillList,
  SkillListSchema,
} from '../gen/harn_pb'
import { CONVERSATION_SNAPSHOT_RESPONSE_LIMIT, PROTOBUF_CONTENT_TYPE } from './constants'
import { ClientError } from './errors'
import { request } from './request'
import { conversationFocusPath, conversationPath } from './urls'

export async function fetchInfo(baseUrl: string, signal?: AbortSignal): Promise<ServerInfo> {
  const bytes = await request(baseUrl, '/v1/info', { method: 'GET', signal })
  return fromBinary(ServerInfoSchema, bytes)
}

export async function listModels(baseUrl: string, signal?: AbortSignal): Promise<ModelList> {
  const bytes = await request(baseUrl, '/v1/models', { method: 'GET', signal })
  return fromBinary(ModelListSchema, bytes)
}

export async function listSkills(baseUrl: string, signal?: AbortSignal): Promise<SkillList> {
  const bytes = await request(baseUrl, '/v1/skills', { method: 'GET', signal })
  return fromBinary(SkillListSchema, bytes)
}

export async function listPaths(baseUrl: string, signal?: AbortSignal): Promise<PathList> {
  const bytes = await request(baseUrl, '/v1/paths', { method: 'GET', signal })
  return fromBinary(PathListSchema, bytes)
}

export async function fetchConfig(baseUrl: string, signal?: AbortSignal): Promise<ConfigView> {
  const bytes = await request(baseUrl, '/v1/config', { method: 'GET', signal })
  return fromBinary(ConfigViewSchema, bytes)
}

export async function updatePluginSetting(
  baseUrl: string,
  pluginId: string,
  key: string,
  value: PluginSettingValue['value'],
  signal?: AbortSignal,
): Promise<ConfigUpdateResult> {
  const body = toBinary(
    PluginSettingUpdateSchema,
    create(PluginSettingUpdateSchema, {
      pluginId,
      key,
      value: create(PluginSettingValueSchema, { value }),
    }),
  )
  const bytes = await request(baseUrl, '/v1/config', {
    method: 'PUT',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(ConfigUpdateResultSchema, bytes)
}

export async function updatePluginEnabled(
  baseUrl: string,
  pluginId: string,
  enabled: boolean,
  signal?: AbortSignal,
): Promise<ConfigUpdateResult> {
  const body = toBinary(
    PluginEnableUpdateSchema,
    create(PluginEnableUpdateSchema, { pluginId, enabled }),
  )
  const bytes = await request(baseUrl, '/v1/config/plugins', {
    method: 'PUT',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(ConfigUpdateResultSchema, bytes)
}

export async function updateCoreConfig(
  baseUrl: string,
  update: CoreConfigPatch,
  signal?: AbortSignal,
): Promise<ConfigUpdateResult> {
  const body = toBinary(CoreConfigUpdateSchema, create(CoreConfigUpdateSchema, update))
  const bytes = await request(baseUrl, '/v1/config/core', {
    method: 'PUT',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(ConfigUpdateResultSchema, bytes)
}

export async function listConversations(
  baseUrl: string,
  signal?: AbortSignal,
): Promise<ConversationList> {
  const bytes = await request(baseUrl, '/v1/conversations', { method: 'GET', signal })
  return fromBinary(ConversationListSchema, bytes)
}

export async function createConversation(
  baseUrl: string,
  signal?: AbortSignal,
): Promise<ConversationRef> {
  const body = toBinary(
    CreateConversationSchema,
    create(CreateConversationSchema, { visibility: ConversationVisibility.USER }),
  )
  const bytes = await request(baseUrl, '/v1/conversations', {
    method: 'POST',
    headers: { 'content-type': PROTOBUF_CONTENT_TYPE },
    body,
    signal,
  })
  return fromBinary(ConversationRefSchema, bytes)
}

export async function clearConversations(baseUrl: string, signal?: AbortSignal): Promise<void> {
  await request(baseUrl, '/v1/conversations', { method: 'DELETE', signal })
}

export async function focusConversation(
  baseUrl: string,
  conversationId: string,
  signal?: AbortSignal,
): Promise<void> {
  await request(baseUrl, conversationFocusPath(conversationId), { method: 'PUT', signal })
}

export async function listSchedules(
  baseUrl: string,
  signal?: AbortSignal,
): Promise<DispatchSchedule[]> {
  const bytes = await request(baseUrl, '/v1/schedules', {
    method: 'GET',
    headers: { accept: 'application/json' },
    signal,
  })
  const schedules = parseScheduleList(parseJson(bytes))
  if (!schedules) throw new ClientError('invalid schedule response')
  return schedules
}

export async function updateSchedule(
  baseUrl: string,
  id: string,
  action: ScheduleAction,
  signal?: AbortSignal,
): Promise<DispatchSchedule> {
  const suffix = action === 'cancel' ? '' : `/${action}`
  const bytes = await request(baseUrl, `/v1/schedules/${encodeURIComponent(id)}${suffix}`, {
    method: action === 'cancel' ? 'DELETE' : 'POST',
    headers: { accept: 'application/json' },
    signal,
  })
  const schedule = parseSchedule(parseJson(bytes))
  if (!schedule) throw new ClientError('invalid schedule response')
  return schedule
}

export async function fetchConversation(
  baseUrl: string,
  conversationId: string,
  signal?: AbortSignal,
): Promise<ConversationSnapshot> {
  const bytes = await request(
    baseUrl,
    conversationPath(conversationId),
    { method: 'GET', signal },
    CONVERSATION_SNAPSHOT_RESPONSE_LIMIT,
  )
  return fromBinary(ConversationSnapshotSchema, bytes)
}

function parseJson(bytes: Uint8Array): unknown {
  try {
    return JSON.parse(new TextDecoder().decode(bytes))
  } catch {
    throw new ClientError('invalid schedule response')
  }
}
