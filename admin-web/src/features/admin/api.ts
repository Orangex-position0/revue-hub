import { deleteJson, getJson, getText, postJson } from '../../lib/http/api'
import type {
  AdminSession,
  DashboardSummary,
  Model,
  ModelDeployment,
  ModelsRouting,
  OpenAiModelList,
  Provider,
  RequestLogDetail,
  RequestLogQuery,
  RequestLogPage,
  VirtualKey,
} from './types'

export function getSession(): Promise<AdminSession> {
  return getJson<AdminSession>('/admin/api/session')
}

export function signIn(adminToken: string): Promise<AdminSession> {
  return postJson<AdminSession>('/admin/api/session', { admin_token: adminToken })
}

export function signOut(csrfToken: string): Promise<{ status: 'ok' }> {
  return deleteJson<{ status: 'ok' }>('/admin/api/session', csrfToken)
}

export function getDashboard(): Promise<DashboardSummary> {
  return getJson<DashboardSummary>('/admin/api/dashboard')
}

export function getProviders(): Promise<Provider[]> {
  return getJson<Provider[]>('/admin/api/providers')
}

export function testProvider(id: string, csrfToken: string): Promise<Provider> {
  return postJson<Provider>(`/admin/api/providers/${id}/test`, {}, csrfToken)
}

export function getModels(): Promise<Model[]> {
  return getJson<Model[]>('/admin/api/models')
}

export function getDeployments(): Promise<ModelDeployment[]> {
  return getJson<ModelDeployment[]>('/admin/api/model-deployments')
}

export function getOpenAiModels(): Promise<OpenAiModelList> {
  return getJson<OpenAiModelList>('/admin/api/openai-models')
}

export async function getModelsRouting(): Promise<ModelsRouting> {
  const [models, deployments, providers, openAiModels] = await Promise.all([
    getModels(),
    getDeployments(),
    getProviders(),
    getOpenAiModels(),
  ])
  return { models, deployments, providers, openAiModels }
}

export function getVirtualKeys(): Promise<VirtualKey[]> {
  return getJson<VirtualKey[]>('/admin/api/virtual-keys')
}

export function getRequestLogs(query: RequestLogQuery = {}): Promise<RequestLogPage> {
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined && value !== '') {
      params.set(key, queryValue(key, value))
    }
  }
  const suffix = params.size > 0 ? `?${params.toString()}` : ''
  return getJson<RequestLogPage>(`/admin/api/request-logs${suffix}`)
}

export function getRequestLogByTrace(traceId: string): Promise<RequestLogDetail> {
  return getJson<RequestLogDetail>(`/admin/api/request-logs/by-trace/${encodeURIComponent(traceId)}`)
}

export function getMetrics(): Promise<string> {
  return getText('/admin/api/metrics')
}

function queryValue(key: string, value: string | number): string {
  if ((key === 'created_from' || key === 'created_to') && typeof value === 'string') {
    return toRfc3339(value)
  }
  return String(value)
}

function toRfc3339(value: string): string {
  if (/[zZ]|[+-]\d{2}:\d{2}$/.test(value)) {
    return value
  }
  return new Date(value).toISOString()
}
