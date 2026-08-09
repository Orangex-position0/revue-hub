import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getModels } from '../features/admin/api'
import { bool, text } from '../features/admin/format'
import type { Model } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface ModelsPageProps {
  onUnauthorized: () => void
}

const columns = [
  { key: 'name', header: 'Name', render: (row: Model) => text(row.name) },
  { key: 'id', header: 'ID', render: (row: Model) => text(row.id) },
  {
    key: 'enabled',
    header: 'Enabled',
    render: (row: Model) => (
      <StatusBadge tone={row.enabled ? 'good' : 'warn'}>{bool(row.enabled)}</StatusBadge>
    ),
  },
]

export function ModelsPage({ onUnauthorized }: ModelsPageProps) {
  const { data, error, loading, refresh } = useResource(getModels, onUnauthorized)

  return (
    <PageFrame
      description="Logical model names exposed by the gateway to callers."
      loading={loading}
      onRefresh={refresh}
      title="Models"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <ResourceTable
          columns={columns}
          emptyLabel="No models configured."
          getRowKey={(row) => row.id}
          rows={data}
        />
      ) : null}
    </PageFrame>
  )
}
