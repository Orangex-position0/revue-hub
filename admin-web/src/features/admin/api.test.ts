import { afterEach, describe, expect, it, vi } from 'vitest'

import { getRequestLogs } from './api'

afterEach(() => {
  vi.restoreAllMocks()
})

describe('admin api client', () => {
  it('serializes request log datetime filters as RFC3339 timestamps', async () => {
    const fetchMock = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response('{"data":[],"limit":25,"offset":0,"total":0}', {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    )

    await getRequestLogs({
      created_from: '2029-01-01T08:30',
      stream_outcome: 'interrupted',
      stream_interruption_class: 'caller_disconnected',
      limit: 25,
      offset: 0,
    })

    const requestedUrl = String(fetchMock.mock.calls[0]?.[0])
    const expected = encodeURIComponent(new Date('2029-01-01T08:30').toISOString())
    expect(requestedUrl).toContain(`created_from=${expected}`)
    expect(requestedUrl).toContain('stream_outcome=interrupted')
    expect(requestedUrl).toContain('stream_interruption_class=caller_disconnected')
  })
})
