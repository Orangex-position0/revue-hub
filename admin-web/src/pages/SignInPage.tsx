import { useState } from 'react'
import type { FormEvent } from 'react'
import { KeyRound } from 'lucide-react'

interface SignInPageProps {
  error: string | null
  loading: boolean
  onSubmit: (adminToken: string) => Promise<void>
}

export function SignInPage({ error, loading, onSubmit }: SignInPageProps) {
  const [adminToken, setAdminToken] = useState('')
  const [submitting, setSubmitting] = useState(false)

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setSubmitting(true)
    await onSubmit(adminToken)
    setSubmitting(false)
    setAdminToken('')
  }

  return (
    <main className="sign-in-page">
      <form className="sign-in-panel" onSubmit={handleSubmit}>
        <div className="brand-mark">
          <KeyRound aria-hidden="true" size={20} />
        </div>
        <h1>Revue Hub Admin</h1>
        <p>Sign in with the shared Admin Token to open the operations console.</p>
        <label htmlFor="admin-token">Admin Token</label>
        <input
          autoComplete="off"
          disabled={loading || submitting}
          id="admin-token"
          onChange={(event) => setAdminToken(event.target.value)}
          type="password"
          value={adminToken}
        />
        {error ? <p className="error-state">{error}</p> : null}
        <button disabled={loading || submitting || !adminToken} type="submit">
          {submitting ? 'Signing in...' : 'Sign in'}
        </button>
      </form>
    </main>
  )
}
