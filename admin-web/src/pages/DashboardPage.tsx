import { Activity, AlertTriangle, Clock, Repeat, Sigma } from 'lucide-react'

import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { getDashboard } from '../features/admin/api'
import { number } from '../features/admin/format'
import { useResource } from '../features/admin/useResource'

interface DashboardPageProps {
  onUnauthorized: () => void
}

export function DashboardPage({ onUnauthorized }: DashboardPageProps) {
  const { data, error, loading, refresh } = useResource(getDashboard, onUnauthorized)

  const metrics = data
    ? [
        { label: 'Requests', value: number(data.request_count), icon: Activity },
        { label: 'Avg latency', value: `${number(data.avg_latency_ms)} ms`, icon: Clock },
        { label: 'Errors', value: number(data.error_count), icon: AlertTriangle },
        { label: 'Fallbacks', value: number(data.fallback_count), icon: Repeat },
        { label: 'Tokens', value: number(data.total_tokens), icon: Sigma },
      ]
    : []

  return (
    <PageFrame
      description="Human-facing overview of gateway traffic, failures, fallback use, and token usage."
      loading={loading}
      onRefresh={refresh}
      title="Dashboard"
    >
      <LoadState error={error} loading={loading} />
      {data ? (
        <div className="metric-grid">
          {metrics.map((metric) => {
            const Icon = metric.icon
            return (
              <div className="metric" key={metric.label}>
                <Icon aria-hidden="true" size={18} />
                <span>{metric.label}</span>
                <strong>{metric.value}</strong>
              </div>
            )
          })}
          <div className="metric">
            <AlertTriangle aria-hidden="true" size={18} />
            <span>Error rate</span>
            <strong>{(data.error_rate * 100).toFixed(1)}%</strong>
          </div>
        </div>
      ) : null}
    </PageFrame>
  )
}
