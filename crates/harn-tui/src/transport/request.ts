import { DEFAULT_RESPONSE_LIMIT } from './constants'
import { ClientError, connectionError, statusMessage } from './errors'
import { endpoint } from './urls'

export async function request(
  baseUrl: string,
  path: string,
  init: RequestInit,
  limit = DEFAULT_RESPONSE_LIMIT,
): Promise<Uint8Array> {
  let response: Response
  try {
    response = await fetch(endpoint(baseUrl, path), init)
  } catch (err) {
    throw connectionError(err)
  }
  const bytes = new Uint8Array(await response.arrayBuffer())
  if (bytes.byteLength > limit) throw new ClientError('response too large')
  if (!response.ok) throw new ClientError(statusMessage(response.status, bytes))
  return bytes
}
