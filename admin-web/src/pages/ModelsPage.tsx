import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getModelsRouting } from '../features/admin/api'
import { bool, number, text } from '../features/admin/format'
import type { Model, ModelDeployment, ModelsRouting, Provider } from '../features/admin/types'
import { useResource } from '../features/admin/useResource'

interface ModelsPageProps {
  onUnauthorized: () => void
}

interface ModelRouteRow {
  model: Model
  deployments: ModelDeployment[]
}

export function ModelsPage({ onUnauthorized }: ModelsPageProps) {
  const { data, error, loading, refresh } = useResource(getModelsRouting, onUnauthorized)

  return (
    <PageFrame
      description="Caller-facing models with their provider routing targets and fallback order."
      loading={loading}
      onRefresh={refresh}
      title="Models & Routing"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <div className="page-stack">
          <section className="section-panel" aria-labelledby="model-routing-heading">
            <h2 id="model-routing-heading">Gateway routing</h2>
            <ResourceTable
              columns={modelColumns(data.providers)}
              emptyLabel="No models configured."
              getRowKey={(row) => row.model.id}
              rows={toModelRows(data)}
            />
          </section>
          <section className="section-panel" aria-labelledby="openai-models-heading">
            <h2 id="openai-models-heading">Caller-facing models</h2>
            <ResourceTable
              columns={[
                { key: 'id', header: 'Model ID', render: (row) => text(row.id) },
                { key: 'owner', header: 'Owned by', render: (row) => text(row.owned_by) },
              ]}
              emptyLabel="No caller-facing models exposed."
              getRowKey={(row) => row.id}
              rows={data.openAiModels.data}
            />
          </section>
        </div>
      ) : null}
    </PageFrame>
  )
}

function toModelRows(data: ModelsRouting): ModelRouteRow[] {
  return data.models.map((model) => ({
    model,
    deployments: data.deployments
      .filter((deployment) => deployment.model_id === model.id)
      .sort((left, right) => left.priority - right.priority),
  }))
}

function modelColumns(providers: Provider[]) {
  return [
    {
      key: 'model',
      header: 'Model',
      render: (row: ModelRouteRow) => (
        <div className="stacked-cell">
          <strong>{text(row.model.name)}</strong>
          <span>{text(row.model.id)}</span>
        </div>
      ),
    },
    {
      key: 'enabled',
      header: 'Enabled',
      render: (row: ModelRouteRow) => (
        <StatusBadge tone={row.model.disabled ? 'warn' : 'good'}>
          {bool(!row.model.disabled)}
        </StatusBadge>
      ),
    },
    {
      key: 'routes',
      header: 'Routes',
      render: (row: ModelRouteRow) =>
        row.deployments.length === 0 ? (
          '-'
        ) : (
          <div className="route-list">
            {row.deployments.map((deployment) => {
              const provider = providers.find((candidate) => candidate.id === deployment.provider_id)
              return (
                <div className="route-item" key={deployment.id}>
                  <span>Priority {number(deployment.priority)}</span>
                  <strong>{text(provider?.name ?? deployment.provider_id)}</strong>
                  <span>{text(deployment.upstream_model_name)}</span>
                  <StatusBadge tone={deployment.disabled ? 'warn' : 'good'}>
                    {deployment.disabled ? 'disabled' : 'active'}
                  </StatusBadge>
                </div>
              )
            })}
          </div>
        ),
    },
  ]
}
