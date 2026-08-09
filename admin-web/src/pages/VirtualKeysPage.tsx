import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getVirtualKeys } from '../features/admin/api'
import { dateTime, number, text } from '../features/admin/format'
import type { VirtualKey } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface VirtualKeysPageProps {
  onUnauthorized: () => void
}

const columns = [
  { key: 'name', header: 'Name', render: (row: VirtualKey) => text(row.name) },
  { key: 'mode', header: 'Key Mode', render: (row: VirtualKey) => text(row.key_kind) },
  {
    key: 'prefix',
    header: 'Prefix',
    render: (row: VirtualKey) => text(row.display_prefix ?? row.key_prefix),
  },
  {
    key: 'budget',
    header: 'Budget tokens',
    render: (row: VirtualKey) => number(row.budget_tokens),
  },
  { key: 'rpm', header: 'RPM', render: (row: VirtualKey) => number(row.rpm_limit) },
  {
    key: 'status',
    header: 'Status',
    render: (row: VirtualKey) => (
      <StatusBadge tone={row.revoked_at ? 'warn' : 'good'}>
        {row.status ?? (row.revoked_at ? 'revoked' : 'active')}
      </StatusBadge>
    ),
  },
  { key: 'expires', header: 'Expires', render: (row: VirtualKey) => dateTime(row.expires_at) },
]

export function VirtualKeysPage({ onUnauthorized }: VirtualKeysPageProps) {
  const { data, error, loading, refresh } = useResource(getVirtualKeys, onUnauthorized)

  return (
    <PageFrame
      description="Gateway credentials used by applications and calling clients."
      loading={loading}
      onRefresh={refresh}
      title="Virtual Keys"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <ResourceTable
          columns={columns}
          emptyLabel="No virtual keys configured."
          getRowKey={(row) => row.id}
          rows={data}
        />
      ) : null}
    </PageFrame>
  )
}
