import { useCallback, useEffect, useState } from 'react'

import { HttpError } from '../../lib/http/api'

interface ResourceState<T> {
  data: T | null
  error: string | null
  loading: boolean
}

export function useResource<T>(
  load: () => Promise<T>,
  onUnauthorized: () => void,
) {
  const [state, setState] = useState<ResourceState<T>>({
    data: null,
    error: null,
    loading: true,
  })

  const refresh = useCallback(async () => {
    setState((current) => ({ ...current, error: null, loading: true }))
    try {
      const data = await load()
      setState({ data, error: null, loading: false })
    } catch (error) {
      if (error instanceof HttpError && error.status === 401) {
        onUnauthorized()
      }
      setState({
        data: null,
        error: error instanceof Error ? error.message : 'Unable to load data',
        loading: false,
      })
    }
  }, [load, onUnauthorized])

  useEffect(() => {
    void refresh()
  }, [refresh])

  return { ...state, refresh }
}
