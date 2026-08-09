interface LoadStateProps {
  error: string | null
  loading: boolean
}

export function LoadState({ error, loading }: LoadStateProps) {
  if (loading) {
    return <p className="load-state">Loading...</p>
  }
  if (error) {
    return <p className="error-state">{error}</p>
  }
  return null
}
