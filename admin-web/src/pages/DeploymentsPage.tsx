import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getDeployments } from '../features/admin/api'
import { bool, number, text } from '../features/admin/format'
import type { ModelDeployment } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface DeploymentsPageProps {
  onUnauthorized: () => void
}

const columns = [
  {
    key: 'model',
    header: 'Model',
    render: (row: ModelDeployment) => text(row.model_name ?? row.model_id),
  },
  {
    key: 'provider',
    header: 'Provider',
    render: (row: ModelDeployment) => text(row.provider_name ?? row.provider_id),
  },
  {
    key: 'upstream',
    header: 'Upstream model',
    render: (row: ModelDeployment) => text(row.upstream_model_name),
  },
  {
    key: 'tokenizer',
    header: 'Tokenizer',
    render: (row: ModelDeployment) => text(row.tokenizer_key),
  },
  { key: 'priority', header: 'Priority', render: (row: ModelDeployment) => number(row.priority) },
  {
    key: 'enabled',
    header: 'Enabled',
    render: (row: ModelDeployment) => (
      <StatusBadge tone={row.disabled ? 'warn' : 'good'}>{bool(!row.disabled)}</StatusBadge>
    ),
  },
]

export function DeploymentsPage({ onUnauthorized }: DeploymentsPageProps) {
  const { data, error, loading, refresh } = useResource(getDeployments, onUnauthorized)

  return (
    <PageFrame
      description="Concrete provider routes used by gateway models and fallback priority."
      loading={loading}
      onRefresh={refresh}
      title="Model Deployments"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <ResourceTable
          columns={columns}
          emptyLabel="No model deployments configured."
          getRowKey={(row) => row.id}
          rows={data}
        />
      ) : null}
    </PageFrame>
  )
}
