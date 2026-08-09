import { RefreshCw } from 'lucide-react'
import type { ReactNode } from 'react'

interface PageFrameProps {
  title: string
  description: string
  loading?: boolean
  onRefresh?: () => void
  children: ReactNode
}

export function PageFrame({
  title,
  description,
  loading = false,
  onRefresh,
  children,
}: PageFrameProps) {
  return (
    <section className="page-frame">
      <header className="page-header">
        <div>
          <h1>{title}</h1>
          <p>{description}</p>
        </div>
        {onRefresh ? (
          <button
            aria-label={`Refresh ${title}`}
            className="icon-button"
            disabled={loading}
            onClick={onRefresh}
            type="button"
          >
            <RefreshCw aria-hidden="true" size={17} />
          </button>
        ) : null}
      </header>
      {children}
    </section>
  )
}
