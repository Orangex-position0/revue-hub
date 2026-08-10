export interface AdminSession {
  status: 'ok'
  csrf_token?: string
  expires_at: string
}

export interface DashboardSummary {
  request_count: number
  avg_latency_ms: number
  error_count: number
  error_rate: number
  fallback_count: number
  prompt_tokens: number
  completion_tokens: number
  total_tokens: number
}

export interface Provider {
  id: string
  name: string
  base_url: string
  api_key_env_var: string
  disabled: boolean
  last_test_status?: string | null
  last_test_message?: string | null
  last_test_latency_ms?: number | null
  last_tested_at?: string | null
}

export interface Model {
  id: string
  name: string
  disabled: boolean
}

export interface ModelDeployment {
  id: string
  model_id: string
  model_name?: string
  provider_id: string
  provider_name?: string
  upstream_model_name: string
  priority: number
  disabled: boolean
}

export interface VirtualKey {
  id: string
  name: string
  key_kind: 'test' | 'live'
  key_prefix?: string
  display_prefix?: string
  budget_tokens: number | null
  used_tokens: number
  remaining_tokens?: number | null
  rpm_limit: number | null
  tpm_limit?: number | null
  expires_at?: string | null
  revoked_at?: string | null
  status?: string
}

export interface RequestLog {
  id: string
  trace_id?: string
  virtual_key_id?: string | null
  model_id?: string | null
  model_name: string | null
  provider_id?: string | null
  provider_name: string | null
  status_code: number
  latency_ms: number
  fallback_used: boolean
  is_streaming?: boolean
  attempt_count?: number
  routing_outcome?: string | null
  error_code: string | null
  error_message: string | null
  prompt_tokens: number | null
  completion_tokens: number | null
  total_tokens: number | null
  created_at: string
}

export interface RequestLogPage {
  data: RequestLog[]
  limit: number
  offset: number
  total: number
}

export interface RequestLogQuery {
  created_from?: string
  created_to?: string
  virtual_key_id?: string
  provider_id?: string
  model_id?: string
  model_name?: string
  status_code?: string
  status_min?: string
  status_max?: string
  error_code?: string
  has_error?: string
  limit?: number
  offset?: number
}

export interface OpenAiModel {
  id: string
  object: 'model'
  created: number
  owned_by: string
}

export interface OpenAiModelList {
  object: 'list'
  data: OpenAiModel[]
}

export interface ModelsRouting {
  models: Model[]
  deployments: ModelDeployment[]
  providers: Provider[]
  openAiModels: OpenAiModelList
}
