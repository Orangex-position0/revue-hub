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
    header: 'Used / Budget',
    render: (row: VirtualKey) => `${number(row.used_tokens)} / ${budgetLabel(row.budget_tokens)}`,
  },
  {
    key: 'remaining',
    header: 'Remaining',
    render: (row: VirtualKey) => remainingLabel(row),
  },
  { key: 'rpm', header: 'RPM', render: (row: VirtualKey) => number(row.rpm_limit) },
  { key: 'tpm', header: 'TPM', render: (row: VirtualKey) => number(row.tpm_limit) },
  {
    key: 'status',
    header: 'Status',
    render: (row: VirtualKey) => (
      <StatusBadge tone={keyStatus(row) === 'active' ? 'good' : 'warn'}>
        {keyStatus(row)}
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

function budgetLabel(value: number | null): string {
  return value === null ? 'Unlimited' : number(value)
}

function remainingLabel(row: VirtualKey): string {
  if (row.remaining_tokens !== null && row.remaining_tokens !== undefined) {
    return number(row.remaining_tokens)
  }
  if (row.budget_tokens === null) {
    return 'Unlimited'
  }
  return number(Math.max(row.budget_tokens - row.used_tokens, 0))
}

function keyStatus(row: VirtualKey): string {
  if (row.status) {
    return row.status
  }
  if (row.revoked_at) {
    return 'revoked'
  }
  if (row.expires_at && Date.parse(row.expires_at) <= Date.now()) {
    return 'expired'
  }
  return 'active'
}
