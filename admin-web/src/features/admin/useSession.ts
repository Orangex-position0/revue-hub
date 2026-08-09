import { useCallback, useEffect, useState } from 'react'

import { HttpError } from '../../lib/http/api'
import { getSession, signIn, signOut } from './api'

type SessionState =
  | { status: 'checking'; csrfToken: null; error: null }
  | { status: 'signed-out'; csrfToken: null; error: string | null }
  | { status: 'active'; csrfToken: string; error: null }

export function useSession() {
  const [state, setState] = useState<SessionState>({
    status: 'checking',
    csrfToken: null,
    error: null,
  })

  const refresh = useCallback(async () => {
    try {
      const session = await getSession()
      setState({
        status: 'active',
        csrfToken: session.csrf_token ?? '',
        error: null,
      })
    } catch (error) {
      if (error instanceof HttpError && error.status === 401) {
        setState({ status: 'signed-out', csrfToken: null, error: null })
        return
      }
      setState({
        status: 'signed-out',
        csrfToken: null,
        error: error instanceof Error ? error.message : 'Unable to check session',
      })
    }
  }, [])

  useEffect(() => {
    void refresh()
  }, [refresh])

  const submitToken = useCallback(async (adminToken: string) => {
    try {
      const session = await signIn(adminToken)
      setState({
        status: 'active',
        csrfToken: session.csrf_token ?? '',
        error: null,
      })
    } catch (error) {
      setState({
        status: 'signed-out',
        csrfToken: null,
        error: error instanceof Error ? error.message : 'Sign-in failed',
      })
    }
  }, [])

  const endSession = useCallback(async () => {
    if (state.status !== 'active') {
      return
    }
    await signOut(state.csrfToken)
    setState({ status: 'signed-out', csrfToken: null, error: null })
  }, [state])

  const expireSession = useCallback(() => {
    setState({ status: 'signed-out', csrfToken: null, error: 'Session expired' })
  }, [])

  return {
    csrfToken: state.status === 'active' ? state.csrfToken : null,
    error: state.error,
    isActive: state.status === 'active',
    isChecking: state.status === 'checking',
    expireSession,
    refresh,
    submitToken,
    endSession,
  }
}
