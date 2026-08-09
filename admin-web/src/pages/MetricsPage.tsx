import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { getMetrics } from '../features/admin/api'
import { useResource } from '../features/admin/useResource'

interface MetricsPageProps {
  onUnauthorized: () => void
}

export function MetricsPage({ onUnauthorized }: MetricsPageProps) {
  const { data, error, loading, refresh } = useResource(getMetrics, onUnauthorized)

  return (
    <PageFrame
      description="Machine-readable Prometheus metrics exposed for monitoring systems."
      loading={loading}
      onRefresh={refresh}
      title="Metrics"
    >
      <LoadState error={error} loading={loading} />
      {data ? <pre className="metrics-text">{data}</pre> : null}
    </PageFrame>
  )
}
