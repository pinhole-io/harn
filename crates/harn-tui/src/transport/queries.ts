import { create, fromBinary, toBinary } from '@bufbuild/protobuf'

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
  CreateConversationSchema,
  type ModelList,
  ModelListSchema,
  PluginSettingUpdateSchema,
  type PluginSettingValue,
  PluginSettingValueSchema,
  type ServerInfo,
  ServerInfoSchema,
} from '../gen/harn_pb'
import { CONVERSATION_SNAPSHOT_RESPONSE_LIMIT, PROTOBUF_CONTENT_TYPE } from './constants'
import { request } from './request'
import { conversationPath } from './urls'

export async function fetchInfo(baseUrl: string, signal?: AbortSignal): Promise<ServerInfo> {
  const bytes = await request(baseUrl, '/v1/info', { method: 'GET', signal })
  return fromBinary(ServerInfoSchema, bytes)
}

export async function listModels(baseUrl: string, signal?: AbortSignal): Promise<ModelList> {
  const bytes = await request(baseUrl, '/v1/models', { method: 'GET', signal })
  return fromBinary(ModelListSchema, bytes)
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
