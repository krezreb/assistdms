// Hand-written while the API is a handful of endpoints; generate from OpenAPI once it grows (SPEC.md §12).

export type Role = 'admin' | 'editor' | 'viewer'

export interface Library {
  id: string
  name: string
  role: Role
}

export interface Me {
  id: string
  username: string
  is_admin: boolean
  csrf_token: string
  libraries: Library[]
}

export interface Source {
  id: string
  library_id: string
  name: string
  kind: 'archive' | 'inbox'
  mount: string
  path: string
  available: number
  missing: number
  last_scan_status: 'running' | 'complete' | 'failed' | null
  last_scan_finished_at: string | null
  last_scan_error: string | null
}

export interface DocumentRow {
  id: string
  library_id: string
  title: string
  mime: string
  size_bytes: number
  available: boolean
  created_at: string
}

export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

let csrfToken = ''

export function setCsrfToken(token: string) {
  csrfToken = token
}

export function api<T = void>(method: string, path: string, body?: unknown): Promise<T> {
  const json = body === undefined ? undefined : JSON.stringify(body)
  return request<T>(method, path, json, 'application/json')
}

/** Streams a file to an inbox; the server keeps `file.name` only as the document title. */
export function upload(inboxId: string, file: File): Promise<{ item_id: string }> {
  const path = `/inboxes/${inboxId}/uploads?name=${encodeURIComponent(file.name)}`
  return request('POST', path, file, 'application/octet-stream')
}

async function request<T>(method: string, path: string, body: BodyInit | undefined, type: string): Promise<T> {
  const headers: Record<string, string> = {}
  if (body !== undefined) headers['Content-Type'] = type
  if (method !== 'GET') headers['X-CSRF-Token'] = csrfToken
  const res = await fetch(`/api/v1${path}`, { method, headers, body })
  if (!res.ok) {
    const problem = await res.json().catch(() => null)
    throw new ApiError(res.status, problem?.detail ?? `${res.status} ${res.statusText}`)
  }
  return (res.status === 204 ? undefined : await res.json()) as T
}
