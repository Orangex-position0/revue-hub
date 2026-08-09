import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getRequestLogs } from '../features/admin/api'
import { bool, dateTime, number, text } from '../features/admin/format'
import type { RequestLog } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface RequestLogsPageProps {
  onUnauthorized: () => void
}

const columns = [
  { key: 'created', header: 'Created', render: (row: RequestLog) => dateTime(row.created_at) },
  { key: 'model', header: 'Model', render: (row: RequestLog) => text(row.model_name) },
  { key: 'provider', header: 'Provider', render: (row: RequestLog) => text(row.provider_name) },
  {
    key: 'status',
    header: 'Status',
    render: (row: RequestLog) => (
      <StatusBadge tone={row.status_code >= 400 ? 'warn' : 'good'}>
        {String(row.status_code)}
      </StatusBadge>
    ),
  },
  { key: 'latency', header: 'Latency', render: (row: RequestLog) => `${number(row.latency_ms)} ms` },
  { key: 'fallback', header: 'Fallback', render: (row: RequestLog) => bool(row.fallback_used) },
  { key: 'tokens', header: 'Tokens', render: (row: RequestLog) => number(row.total_tokens) },
]

export function RequestLogsPage({ onUnauthorized }: RequestLogsPageProps) {
  const { data, error, loading, refresh } = useResource(getRequestLogs, onUnauthorized)

  return (
    <PageFrame
      description="Metadata-only audit records for recent gateway requests."
      loading={loading}
      onRefresh={refresh}
      title="Request Logs"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <>
          <p className="table-note">
            Showing {data.data.length} of {number(data.total)} request logs.
          </p>
          <ResourceTable
            columns={columns}
            emptyLabel="No request logs recorded."
            getRowKey={(row) => row.id}
            rows={data.data}
          />
        </>
      ) : null}
    </PageFrame>
  )
}
