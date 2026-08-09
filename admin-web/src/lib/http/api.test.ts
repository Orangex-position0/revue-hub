import { describe, expect, it, vi } from 'vitest'

import { HttpError, getJson } from './api'

describe('api helpers', () => {
  it('throws an HttpError for unauthorized responses', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response('{"error":{"message":"Session expired","code":"unauthorized"}}', {
        status: 401,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    await expect(getJson('/admin/api/session')).rejects.toMatchObject({
      code: 'unauthorized',
      message: 'Session expired',
      status: 401,
    } satisfies Partial<HttpError>)
  })
})
