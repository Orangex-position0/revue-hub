import { useCallback, useEffect, useState } from 'react'

import { LoadState } from '../components/LoadState'
import { PageFrame } from '../components/PageFrame'
import { ResourceTable } from '../components/ResourceTable'
import { StatusBadge } from '../components/StatusBadge'
import { getRequestLogByTrace, getRequestLogs } from '../features/admin/api'
import { bool, dateTime, number, text } from '../features/admin/format'
import type { RequestLog, RequestLogPage, RequestLogQuery } from '../features/admin/types'
import { HttpError } from '../lib/http/api'

interface RequestLogsPageProps {
  onUnauthorized: () => void
}

const defaultFilters: RequestLogQuery = {
  limit: 25,
  offset: 0,
}

export function RequestLogsPage({ onUnauthorized }: RequestLogsPageProps) {
  const [draftFilters, setDraftFilters] = useState<RequestLogQuery>(defaultFilters)
  const [appliedFilters, setAppliedFilters] = useState<RequestLogQuery>(defaultFilters)
  const [page, setPage] = useState<RequestLogPage | null>(null)
  const [selected, setSelected] = useState<RequestLog | null>(null)
  const [traceId, setTraceId] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const logs = await getRequestLogs(appliedFilters)
      setPage(logs)
    } catch (loadError) {
      handleError(loadError, onUnauthorized, setError)
    } finally {
      setLoading(false)
    }
  }, [appliedFilters, onUnauthorized])

  useEffect(() => {
    void load()
  }, [load])

  const columns = [
    { key: 'created', header: 'Created', render: (row: RequestLog) => dateTime(row.created_at) },
    { key: 'model', header: 'Model', render: (row: RequestLog) => text(row.model_name) },
    { key: 'provider', header: 'Provider', render: (row: RequestLog) => text(row.provider_name) },
    {
      key: 'status',
      header: 'Status',
      render: (row: RequestLog) => (
        <StatusBadge tone={row.status_code >= 400 ? 'warn' : 'good'}>
          {String(row.status_code)}
        </StatusBadge>
      ),
    },
    {
      key: 'latency',
      header: 'Latency',
      render: (row: RequestLog) => `${number(row.latency_ms)} ms`,
    },
    { key: 'fallback', header: 'Fallback', render: (row: RequestLog) => bool(row.fallback_used) },
    { key: 'tokens', header: 'Tokens', render: (row: RequestLog) => number(row.total_tokens) },
    { key: 'error', header: 'Error', render: (row: RequestLog) => text(row.error_code) },
    {
      key: 'actions',
      header: 'Actions',
      render: (row: RequestLog) => (
        <button
          aria-label={`View request log ${row.trace_id ?? row.id}`}
          className="text-button compact"
          onClick={() => setSelected(row)}
          type="button"
        >
          View
        </button>
      ),
    },
  ]

  async function lookupTrace() {
    if (!traceId.trim()) {
      return
    }
    setError(null)
    try {
      setSelected(await getRequestLogByTrace(traceId.trim()))
    } catch (lookupError) {
      handleError(lookupError, onUnauthorized, setError)
    }
  }

  function applyFilters() {
    setSelected(null)
    setAppliedFilters({ ...draftFilters, offset: 0 })
  }

  function pageBy(delta: number) {
    const limit = Number(appliedFilters.limit ?? 25)
    const offset = Math.max(Number(appliedFilters.offset ?? 0) + delta * limit, 0)
    setDraftFilters((current) => ({ ...current, limit, offset }))
    setAppliedFilters((current) => ({ ...current, limit, offset }))
  }

  return (
    <PageFrame
      description="Metadata-only audit records for recent gateway requests."
      loading={loading}
      onRefresh={load}
      title="Request Logs"
    >
      <form
        className="filter-bar"
        onSubmit={(event) => {
          event.preventDefault()
          applyFilters()
        }}
      >
        <Field
          label="Created from"
          name="created_from"
          onChange={setDraftFilters}
          type="datetime-local"
          value={draftFilters.created_from}
        />
        <Field
          label="Created to"
          name="created_to"
          onChange={setDraftFilters}
          type="datetime-local"
          value={draftFilters.created_to}
        />
        <Field
          label="Virtual key ID"
          name="virtual_key_id"
          onChange={setDraftFilters}
          value={draftFilters.virtual_key_id}
        />
        <Field
          label="Provider ID"
          name="provider_id"
          onChange={setDraftFilters}
          value={draftFilters.provider_id}
        />
        <Field
          label="Model ID"
          name="model_id"
          onChange={setDraftFilters}
          value={draftFilters.model_id}
        />
        <Field
          label="Model name"
          name="model_name"
          onChange={setDraftFilters}
          value={draftFilters.model_name}
        />
        <Field
          label="Status code"
          name="status_code"
          onChange={setDraftFilters}
          type="number"
          value={draftFilters.status_code}
        />
        <Field
          label="Minimum status"
          name="status_min"
          onChange={setDraftFilters}
          type="number"
          value={draftFilters.status_min}
        />
        <Field
          label="Maximum status"
          name="status_max"
          onChange={setDraftFilters}
          type="number"
          value={draftFilters.status_max}
        />
        <Field
          label="Error code"
          name="error_code"
          onChange={setDraftFilters}
          value={draftFilters.error_code}
        />
        <label className="field">
          <span>Has error</span>
          <select
            aria-label="Has error"
            value={draftFilters.has_error ?? ''}
            onChange={(event) =>
              setDraftFilters((current) => ({
                ...current,
                has_error: event.target.value,
              }))
            }
          >
            <option value="">Any</option>
            <option value="true">Yes</option>
            <option value="false">No</option>
          </select>
        </label>
        <label className="field short">
          <span>Limit</span>
          <select
            value={draftFilters.limit ?? 25}
            onChange={(event) =>
              setDraftFilters((current) => ({
                ...current,
                limit: Number(event.target.value),
              }))
            }
          >
            <option value="25">25</option>
            <option value="50">50</option>
            <option value="100">100</option>
          </select>
        </label>
        <button className="text-button" type="submit">
          Apply filters
        </button>
      </form>
      <div className="trace-lookup">
        <label className="field">
          <span>Trace ID</span>
          <input value={traceId} onChange={(event) => setTraceId(event.target.value)} />
        </label>
        <button className="text-button" onClick={() => void lookupTrace()} type="button">
          Find trace
        </button>
      </div>
      <LoadState error={error} loading={loading} />
      {page ? (
        <div className="request-log-layout">
          <div className="request-log-main">
            <div className="table-toolbar">
              <p className="table-note">
                Showing {page.data.length} of {number(page.total)} request logs.
              </p>
              <div className="button-row">
                <button
                  className="text-button compact"
                  disabled={page.offset === 0}
                  onClick={() => pageBy(-1)}
                  type="button"
                >
                  Previous
                </button>
                <button
                  className="text-button compact"
                  disabled={page.offset + page.limit >= page.total}
                  onClick={() => pageBy(1)}
                  type="button"
                >
                  Next
                </button>
              </div>
            </div>
            <ResourceTable
              columns={columns}
              emptyLabel="No request logs recorded."
              getRowKey={(row) => row.id}
              rows={page.data}
            />
          </div>
          {selected ? <RequestLogDetail log={selected} onClose={() => setSelected(null)} /> : null}
        </div>
      ) : null}
    </PageFrame>
  )
}

interface FieldProps {
  label: string
  name: keyof RequestLogQuery
  onChange: (updater: (current: RequestLogQuery) => RequestLogQuery) => void
  type?: string
  value?: string | number | undefined
}

function Field({ label, name, onChange, type = 'text', value }: FieldProps) {
  return (
    <label className="field">
      <span>{label}</span>
      <input
        aria-label={label}
        type={type}
        value={value ?? ''}
        onChange={(event) =>
          onChange((current) => ({
            ...current,
            [name]: event.target.value,
          }))
        }
      />
    </label>
  )
}

function RequestLogDetail({ log, onClose }: { log: RequestLog; onClose: () => void }) {
  return (
    <aside aria-label="Request log detail" className="detail-panel">
      <div className="detail-header">
        <h2>Request detail</h2>
        <button className="icon-button" aria-label="Close request log detail" onClick={onClose}>
          x
        </button>
      </div>
      <dl className="detail-list">
        <Detail label="Trace ID" value={log.trace_id} />
        <Detail label="Request ID" value={log.id} />
        <Detail label="Virtual Key ID" value={log.virtual_key_id} />
        <Detail label="Model" value={log.model_name} />
        <Detail label="Model ID" value={log.model_id} />
        <Detail label="Provider" value={log.provider_name} />
        <Detail label="Provider ID" value={log.provider_id} />
        <Detail label="Status" value={log.status_code} />
        <Detail label="Error code" value={log.error_code} />
        <Detail label="Error message" value={log.error_message} />
        <Detail label="Latency" value={`${number(log.latency_ms)} ms`} />
        <Detail label="Streaming" value={bool(Boolean(log.is_streaming))} />
        <Detail label="Fallback" value={bool(log.fallback_used)} />
        <Detail label="Attempt count" value={log.attempt_count} />
        <Detail label="Routing outcome" value={log.routing_outcome} />
        <Detail label="Prompt tokens" value={log.prompt_tokens} />
        <Detail label="Completion tokens" value={log.completion_tokens} />
        <Detail label="Total tokens" value={log.total_tokens} />
        <Detail label="Created" value={dateTime(log.created_at)} />
      </dl>
    </aside>
  )
}

function Detail({ label, value }: { label: string; value: unknown }) {
  return (
    <>
      <dt>{label}</dt>
      <dd>{text(value)}</dd>
    </>
  )
}

function handleError(
  error: unknown,
  onUnauthorized: () => void,
  setError: (message: string) => void,
) {
  if (error instanceof HttpError && error.status === 401) {
    onUnauthorized()
  }
  setError(error instanceof Error ? error.message : 'Unable to load request logs')
}
