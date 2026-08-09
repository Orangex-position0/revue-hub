import { render, screen } from '@testing-library/react'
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
      return new Response('{}', { status: 404 })
    })

    render(
      <MemoryRouter initialEntries={['/models']}>
        <AdminApp />
      </MemoryRouter>,
    )

    expect(await screen.findByText('Admin session active')).toBeVisible()
    expect(screen.getByRole('heading', { name: 'Models' })).toBeVisible()
    expect(await screen.findByText('No models configured.')).toBeVisible()
  })
})
