// Hand-written while the API is small; generate from OpenAPI once it grows (SPEC.md §12).
import { ref } from 'vue'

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

export type ExtractionStatus = 'pending' | 'done' | 'partial' | 'failed'

export interface DocumentRow {
  id: string
  library_id: string
  title: string
  document_date: string | null
  doc_type: string | null
  tags: string[]
  mime: string
  size_bytes: number
  page_count: number | null
  extraction_status: ExtractionStatus
  available: boolean
  created_at: string
}

export interface DocumentDetail {
  id: string
  library_id: string
  title: string
  document_date: string | null
  doc_type: string | null
  tags: string[]
  notes: string | null
  version: number
  revision_id: string
  mime: string
  size_bytes: number
  sha256: string
  page_count: number | null
  extraction_status: ExtractionStatus
  extraction_failure: string | null
  extraction_message: string | null
  extraction_job: string | null
  available: boolean
  locations: { source_name: string; source_kind: string; rel_path: string; state: string }[]
}

export interface PageText {
  page_no: number
  text: string
  method: 'native' | 'ocr' | 'none'
  ocr_confidence: number | null
}

export interface SearchHit {
  document_id: string
  library_id: string
  title: string
  revision_id: string
  mime: string
  page: number
  exact: boolean
  /** Page text around the match; keyword matches wrap terms in U+E000 ... U+E001. */
  snippet: string
  matched: ('keyword' | 'semantic')[]
}

export type SearchMode = 'hybrid' | 'keyword' | 'semantic'

export interface SearchResponse {
  results: SearchHit[]
  next_cursor: string | null
  /** The mode actually used: hybrid falls back to keyword without an embedding model. */
  mode: SearchMode
  warnings: string[]
}

export interface EmbeddingModel {
  id: string
  provider: string
  name: string
  digest: string
  dimensions: number
  status: 'building' | 'ready' | 'active' | 'retired'
  covered: number
  total: number
}

export class ApiError extends Error {
  status: number
  constructor(status: number, message: string) {
    super(message)
    this.status = status
  }
}

/** False while the server cannot be reached; the app shows a disconnected state. */
export const connected = ref(true)

let csrfToken = ''

export function setCsrfToken(token: string) {
  csrfToken = token
}

export function api<T = void>(
  method: string,
  path: string,
  body?: unknown,
  headers: Record<string, string> = {},
): Promise<T> {
  const json = body === undefined ? undefined : JSON.stringify(body)
  return request<T>(method, path, json, 'application/json', headers)
}

/** Streams a file to an inbox; the server keeps `file.name` only as the document title. */
export function upload(inboxId: string, file: File): Promise<{ item_id: string }> {
  const path = `/inboxes/${inboxId}/uploads?name=${encodeURIComponent(file.name)}`
  return request('POST', path, file, 'application/octet-stream')
}

async function request<T>(
  method: string,
  path: string,
  body: BodyInit | undefined,
  type: string,
  extra: Record<string, string> = {},
): Promise<T> {
  const headers: Record<string, string> = { ...extra }
  if (body !== undefined) headers['Content-Type'] = type
  if (method !== 'GET') headers['X-CSRF-Token'] = csrfToken
  let res: Response
  try {
    res = await fetch(`/api/v1${path}`, { method, headers, body })
  } catch {
    connected.value = false
    throw new ApiError(0, 'Cannot reach the server.')
  }
  connected.value = true
  if (!res.ok) {
    const problem = await res.json().catch(() => null)
    throw new ApiError(res.status, problem?.detail ?? `${res.status} ${res.statusText}`)
  }
  return (res.status === 204 ? undefined : await res.json()) as T
}
