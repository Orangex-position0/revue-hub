import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getProviders } from '../features/admin/api'
import { bool, dateTime, number, text } from '../features/admin/format'
import type { Provider } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface ProvidersPageProps {
  onUnauthorized: () => void
}

const columns = [
  { key: 'name', header: 'Name', render: (row: Provider) => text(row.name) },
  { key: 'kind', header: 'Kind', render: (row: Provider) => text(row.kind) },
  { key: 'base_url', header: 'Base URL', render: (row: Provider) => text(row.base_url) },
  {
    key: 'enabled',
    header: 'Enabled',
    render: (row: Provider) => (
      <StatusBadge tone={row.enabled ? 'good' : 'warn'}>{bool(row.enabled)}</StatusBadge>
    ),
  },
  {
    key: 'test',
    header: 'Latest test',
    render: (row: Provider) =>
      row.latest_test_status
        ? `${row.latest_test_status} ${number(row.latest_test_latency_ms)} ms`
        : '-',
  },
  {
    key: 'tested_at',
    header: 'Tested at',
    render: (row: Provider) => dateTime(row.latest_tested_at),
  },
]

export function ProvidersPage({ onUnauthorized }: ProvidersPageProps) {
  const { data, error, loading, refresh } = useResource(getProviders, onUnauthorized)

  return (
    <PageFrame
      description="Upstream OpenAI-compatible services configured for gateway routing."
      loading={loading}
      onRefresh={refresh}
      title="Providers"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <ResourceTable
          columns={columns}
          emptyLabel="No providers configured."
          getRowKey={(row) => row.id}
          rows={data}
        />
      ) : null}
    </PageFrame>
  )
}
