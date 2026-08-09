import { deleteJson, getJson, getText, postJson } from '../../lib/http/api'
import type {
  AdminSession,
  DashboardSummary,
  Model,
  ModelDeployment,
  Provider,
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

export function getModels(): Promise<Model[]> {
  return getJson<Model[]>('/admin/api/models')
}

export function getDeployments(): Promise<ModelDeployment[]> {
  return getJson<ModelDeployment[]>('/admin/api/model-deployments')
}

export function getVirtualKeys(): Promise<VirtualKey[]> {
  return getJson<VirtualKey[]>('/admin/api/virtual-keys')
}

export function getRequestLogs(): Promise<RequestLogPage> {
  return getJson<RequestLogPage>('/admin/api/request-logs')
}

export function getMetrics(): Promise<string> {
  return getText('/admin/api/metrics')
}
