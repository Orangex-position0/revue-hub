import { useMemo, useState } from 'react'

import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getProviders, testProvider } from '../features/admin/api'
import { bool, dateTime, number, text } from '../features/admin/format'
import type { Provider } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'
import { HttpError } from '../lib/http/api'

interface ProvidersPageProps {
  csrfToken: string
  onUnauthorized: () => void
}

export function ProvidersPage({ csrfToken, onUnauthorized }: ProvidersPageProps) {
  const { data, error, loading, refresh } = useResource(getProviders, onUnauthorized)
  const [overrides, setOverrides] = useState<Record<string, Provider>>({})
  const [testingId, setTestingId] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const rows = useMemo(
    () => data?.map((provider) => overrides[provider.id] ?? provider) ?? [],
    [data, overrides],
  )

  const columns = [
    { key: 'name', header: 'Name', render: (row: Provider) => text(row.name) },
    { key: 'base_url', header: 'Base URL', render: (row: Provider) => text(row.base_url) },
    {
      key: 'enabled',
      header: 'Enabled',
      render: (row: Provider) => (
        <StatusBadge tone={row.disabled ? 'warn' : 'good'}>{bool(!row.disabled)}</StatusBadge>
      ),
    },
    {
      key: 'test',
      header: 'Latest test',
      render: (row: Provider) => (
        <div className="stacked-cell">
          <StatusBadge tone={testTone(row.last_test_status)}>
            {row.last_test_status ?? 'Not tested'}
          </StatusBadge>
          {row.last_test_latency_ms === null || row.last_test_latency_ms === undefined ? null : (
            <span>{number(row.last_test_latency_ms)} ms</span>
          )}
          {row.last_test_message ? <span>{row.last_test_message}</span> : null}
        </div>
      ),
    },
    {
      key: 'tested_at',
      header: 'Tested at',
      render: (row: Provider) => dateTime(row.last_tested_at),
    },
    {
      key: 'actions',
      header: 'Actions',
      render: (row: Provider) => (
        <button
          aria-label={`Test ${row.name}`}
          className="text-button compact"
          disabled={testingId === row.id}
          onClick={() => void runTest(row.id)}
          type="button"
        >
          {testingId === row.id ? 'Testing' : 'Test'}
        </button>
      ),
    },
  ]

  async function runTest(id: string) {
    setTestingId(id)
    setActionError(null)
    try {
      const tested = await testProvider(id, csrfToken)
      setOverrides((current) => ({ ...current, [id]: tested }))
    } catch (error) {
      if (error instanceof HttpError && error.status === 401) {
        onUnauthorized()
      }
      setActionError(error instanceof Error ? error.message : 'Unable to test provider')
    } finally {
      setTestingId(null)
    }
  }

  return (
    <PageFrame
      description="Upstream OpenAI-compatible services configured for gateway routing."
      loading={loading}
      onRefresh={refresh}
      title="Providers"
    >
      <LoadState error={error} loading={loading} />
      {actionError ? <p className="error-state">{actionError}</p> : null}
      {data ? (
        <ResourceTable
          columns={columns}
          emptyLabel="No providers configured."
          getRowKey={(row) => row.id}
          rows={rows}
        />
      ) : null}
    </PageFrame>
  )
}

function testTone(status: string | null | undefined) {
  if (status === 'success') {
    return 'good' as const
  }
  if (status) {
    return 'warn' as const
  }
  return 'neutral' as const
}
