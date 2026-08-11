import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AdminApp } from './AdminApp'

afterEach(() => {
  vi.restoreAllMocks()
})

describe('AdminApp', () => {
  it('shows sign-in when there is no active session', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response('{"error":{"message":"Session expired"}}', {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    render(
      <MemoryRouter>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByRole('heading', { name: 'Revue Hub Admin' })).toBeVisible()
    expect(screen.getByLabelText('Admin Token')).toBeVisible()
  })

  it('renders the shell and routed page for an active session', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url === '/admin/api/session') {
        return new Response(
          '{"status":"ok","csrf_token":"csrf-token","expires_at":"2030-01-01T00:00:00Z"}',
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url === '/admin/api/models') {
        return new Response('[]', {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === '/admin/api/model-deployments' || url === '/admin/api/providers') {
        return new Response('[]', {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === '/admin/api/openai-models') {
        return jsonResponse({ object: 'list', data: [] })
      }
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/models']}>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByText('Admin session active')).toBeVisible()
    expect(screen.getByRole('heading', { name: 'Models & Routing' })).toBeVisible()
    expect(await screen.findByText('No models configured.')).toBeVisible()
  })

  it('lets admins run a provider connectivity test from the providers page', async () => {
    const fetchMock = vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = String(input)
      if (url === '/admin/api/session') {
        return jsonResponse({
          status: 'ok',
          csrf_token: 'csrf-token',
          expires_at: '2030-01-01T00:00:00Z',
        })
      }
      if (url === '/admin/api/providers/91000000-0000-0000-0000-000000000001/test') {
        expect(init?.method).toBe('POST')
        expect((init?.headers as Record<string, string>)['X-CSRF-Token']).toBe('csrf-token')
        return jsonResponse(provider({ last_test_status: 'success', last_test_latency_ms: 42 }))
      }
      if (url === '/admin/api/providers') {
        return jsonResponse([provider()])
      }
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/providers']}>
        <AdminApp />
      </MemoryRouter>,
    )

    const row = await screen.findByRole('row', { name: /primary-openai/i })
    expect(within(row).getByText('Not tested')).toBeVisible()

    fireEvent.click(within(row).getByRole('button', { name: /test primary-openai/i }))

    expect(await screen.findByText('success')).toBeVisible()
    expect(screen.getByText('42 ms')).toBeVisible()
    expect(fetchMock).toHaveBeenCalledWith(
      '/admin/api/providers/91000000-0000-0000-0000-000000000001/test',
      expect.objectContaining({ method: 'POST' }),
    )
  })

  it('shows models with routing deployments and caller-facing models', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url === '/admin/api/session') {
        return jsonResponse({
          status: 'ok',
          csrf_token: 'csrf-token',
          expires_at: '2030-01-01T00:00:00Z',
        })
      }
      if (url === '/admin/api/models') {
        return jsonResponse([
          { id: 'model-1', name: 'gpt-4o-mini', disabled: false },
          { id: 'model-2', name: 'disabled-model', disabled: true },
        ])
      }
      if (url === '/admin/api/model-deployments') {
        return jsonResponse([
          {
            id: 'deployment-1',
            model_id: 'model-1',
            provider_id: 'provider-1',
            upstream_model_name: 'gpt-4o-mini-2024-07-18',
            priority: 0,
            disabled: false,
          },
        ])
      }
      if (url === '/admin/api/providers') {
        return jsonResponse([provider({ id: 'provider-1', name: 'primary-openai' })])
      }
      if (url === '/admin/api/openai-models') {
        return jsonResponse({
          object: 'list',
          data: [{ id: 'gpt-4o-mini', object: 'model', created: 0, owned_by: 'revue-hub' }],
        })
      }
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/models']}>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByRole('heading', { name: 'Models & Routing' })).toBeVisible()
    expect((await screen.findAllByText('gpt-4o-mini')).length).toBeGreaterThan(1)
    expect(screen.getByText('gpt-4o-mini-2024-07-18')).toBeVisible()
    expect(screen.getByText('primary-openai')).toBeVisible()
    expect(screen.getByText('Caller-facing models')).toBeVisible()
  })

  it('filters request logs and opens a side panel detail view', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url === '/admin/api/session') {
        return jsonResponse({
          status: 'ok',
          csrf_token: 'csrf-token',
          expires_at: '2030-01-01T00:00:00Z',
        })
      }
      if (url === '/admin/api/request-logs/by-trace/92000000-0000-0000-0000-000000000001') {
        return jsonResponse(
          requestLog({
            error_code: 'budget_exhausted',
            model_deployment_id: 'deployment-2',
            stream_outcome: 'interrupted',
            stream_interruption_class: 'caller_disconnected',
            route_attempts_complete: true,
            route_attempts: [
              {
                id: 'attempt-1',
                attempt_order: 1,
                provider_id: 'provider-1',
                provider_name: 'primary-openai',
                model_deployment_id: 'deployment-1',
                upstream_model_name: 'gpt-4o-mini-primary',
                started_at: '2029-01-01T00:00:00Z',
                latency_ms: 25,
                outcome: 'failed',
                error_class: 'provider_unavailable',
                upstream_status_code: 503,
                next_attempt_followed: true,
              },
              {
                id: 'attempt-2',
                attempt_order: 2,
                provider_id: 'provider-2',
                provider_name: 'fallback-openai',
                model_deployment_id: 'deployment-2',
                upstream_model_name: 'gpt-4o-mini-fallback',
                started_at: '2029-01-01T00:00:00Z',
                latency_ms: 18,
                outcome: 'succeeded',
                error_class: null,
                upstream_status_code: 200,
                next_attempt_followed: false,
              },
            ],
          }),
        )
      }
      if (url === '/admin/api/request-logs/by-trace/92000000-0000-0000-0000-000000000002') {
        return jsonResponse(
          requestLog({
            trace_id: '92000000-0000-0000-0000-000000000002',
            route_attempts_complete: false,
            route_attempts: [],
          }),
        )
      }
      if (url === '/admin/api/request-logs/by-trace/92000000-0000-0000-0000-000000000003') {
        return jsonResponse(
          requestLog({
            trace_id: '92000000-0000-0000-0000-000000000003',
            route_attempts_complete: true,
            route_attempts: [],
          }),
        )
      }
      if (url.startsWith('/admin/api/request-logs?')) {
        if (url.includes('has_error=true')) {
          expect(url).toContain('status_min=400')
          expect(url).toContain('stream_outcome=interrupted')
          expect(url).toContain('stream_interruption_class=caller_disconnected')
        }
        return jsonResponse({
          data: [
            requestLog({
              error_code: 'budget_exhausted',
              stream_outcome: 'interrupted',
              stream_interruption_class: 'caller_disconnected',
            }),
          ],
          limit: 25,
          offset: 0,
          total: 1,
        })
      }
      if (url === '/admin/api/request-logs') {
        return jsonResponse({
          data: [requestLog({ error_code: 'budget_exhausted' })],
          limit: 25,
          offset: 0,
          total: 1,
        })
      }
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/request-logs']}>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByText('budget_exhausted')).toBeVisible()
    fireEvent.change(screen.getByLabelText('Minimum status'), { target: { value: '400' } })
    fireEvent.change(screen.getByLabelText('Has error'), { target: { value: 'true' } })
    fireEvent.change(screen.getByLabelText('Stream outcome'), {
      target: { value: 'interrupted' },
    })
    fireEvent.change(screen.getByLabelText('Interruption class'), {
      target: { value: 'caller_disconnected' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Apply filters' }))

    await waitFor(() => {
      expect(screen.getByText('Showing 1 of 1 request logs.')).toBeVisible()
    })

    fireEvent.click(screen.getByRole('button', { name: /view request log/i }))
    expect(await screen.findByRole('complementary', { name: 'Request log detail' })).toBeVisible()
    expect(screen.getByText('92000000-0000-0000-0000-000000000001')).toBeVisible()
    expect(await screen.findByRole('table', { name: 'Route attempts' })).toBeVisible()
    expect(screen.getByText('fallback-openai')).toBeVisible()
    expect(screen.getByText('provider_unavailable')).toBeVisible()
    expect(screen.getByText('deployment-2')).toBeVisible()
    expect(screen.getAllByText('interrupted').length).toBeGreaterThan(0)
    expect(screen.getAllByText('caller_disconnected').length).toBeGreaterThan(0)

    fireEvent.change(screen.getByLabelText('Trace ID'), {
      target: { value: '92000000-0000-0000-0000-000000000002' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Find trace' }))
    expect(await screen.findByText('Attempt details were not recorded.')).toBeVisible()

    fireEvent.change(screen.getByLabelText('Trace ID'), {
      target: { value: '92000000-0000-0000-0000-000000000003' },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Find trace' }))
    expect(await screen.findByText('No provider attempt was started.')).toBeVisible()
  })

  it('shows virtual key usage, remaining budget, limits, and status', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url === '/admin/api/session') {
        return jsonResponse({
          status: 'ok',
          csrf_token: 'csrf-token',
          expires_at: '2030-01-01T00:00:00Z',
        })
      }
      if (url === '/admin/api/virtual-keys') {
        return jsonResponse([
          {
            id: 'key-1',
            name: 'batch-worker',
            key_kind: 'live',
            key_prefix: 'rh_live_abcd',
            budget_tokens: 1000,
            used_tokens: 250,
            remaining_tokens: 750,
            rpm_limit: 60,
            tpm_limit: 1200,
            expires_at: '2029-01-01T00:00:00Z',
            revoked_at: null,
          },
        ])
      }
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/virtual-keys']}>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByText('batch-worker')).toBeVisible()
    expect(screen.getByText('250 / 1,000')).toBeVisible()
    expect(screen.getByText('750')).toBeVisible()
    expect(screen.getByText('1,200')).toBeVisible()
    expect(screen.getByText('active')).toBeVisible()
  })
})

function jsonResponse(body: unknown, init?: ResponseInit) {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
    ...init,
  })
}

function provider(overrides: Record<string, unknown> = {}) {
  return {
    id: '91000000-0000-0000-0000-000000000001',
    name: 'primary-openai',
    base_url: 'https://api.openai.test/v1',
    disabled: false,
    last_test_status: null,
    last_test_message: null,
    last_test_latency_ms: null,
    last_tested_at: null,
    ...overrides,
  }
}

function requestLog(overrides: Record<string, unknown> = {}) {
  return {
    id: 'log-1',
    trace_id: '92000000-0000-0000-0000-000000000001',
    virtual_key_id: 'key-1',
    model_id: 'model-1',
    model_name: 'gpt-4o-mini',
    provider_id: 'provider-1',
    provider_name: 'primary-openai',
    status_code: 429,
    latency_ms: 31,
    fallback_used: false,
    is_streaming: false,
    attempt_count: 1,
    routing_outcome: 'not_routed',
    route_attempts_complete: false,
    error_code: null,
    error_message: null,
    prompt_tokens: 10,
    completion_tokens: 0,
    total_tokens: 10,
    created_at: '2029-01-01T00:00:00Z',
    ...overrides,
  }
}
