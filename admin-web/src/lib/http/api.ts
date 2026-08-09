export class HttpError extends Error {
  readonly status: number
  readonly code: string | undefined

  constructor(status: number, message: string, code?: string) {
    super(message)
    this.name = 'HttpError'
    this.status = status
    this.code = code
  }
}

type ErrorBody = {
  error?: {
    message?: string
    code?: string
  }
}

const jsonHeaders = {
  'Content-Type': 'application/json',
}

export async function getJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { credentials: 'same-origin' })
  return parseJsonResponse<T>(response)
}

export async function getText(path: string): Promise<string> {
  const response = await fetch(path, { credentials: 'same-origin' })
  if (!response.ok) {
    throw await toHttpError(response)
  }
  return response.text()
}

export async function postJson<T>(path: string, body: unknown, csrfToken?: string): Promise<T> {
  const response = await fetch(path, {
    method: 'POST',
    credentials: 'same-origin',
    headers: csrfToken
      ? { ...jsonHeaders, 'X-CSRF-Token': csrfToken }
      : jsonHeaders,
    body: JSON.stringify(body),
  })
  return parseJsonResponse<T>(response)
}

export async function deleteJson<T>(path: string, csrfToken: string): Promise<T> {
  const response = await fetch(path, {
    method: 'DELETE',
    credentials: 'same-origin',
    headers: { 'X-CSRF-Token': csrfToken },
  })
  return parseJsonResponse<T>(response)
}

async function parseJsonResponse<T>(response: Response): Promise<T> {
  if (!response.ok) {
    throw await toHttpError(response)
  }
  return response.json() as Promise<T>
}

async function toHttpError(response: Response): Promise<HttpError> {
  const fallback = response.status === 401 ? 'Session expired' : 'Request failed'
  try {
    const body = (await response.json()) as ErrorBody
    return new HttpError(
      response.status,
      body.error?.message ?? fallback,
      body.error?.code,
    )
  } catch {
    return new HttpError(response.status, fallback)
  }
}
