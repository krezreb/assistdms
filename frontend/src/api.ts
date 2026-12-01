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
  /** Inboxes only: approved filings wait while paused. */
  filing_paused: boolean
}

export interface Proposal {
  id: string
  version: number
  origin: 'rule' | 'user'
  status: 'proposed' | 'approved' | 'rejected' | 'superseded'
  dest_source_id: string | null
  dest_name: string | null
  /** Relative path below the destination, already sanitized; exactly what will be created. */
  path: string | null
  /** Problems that prevent approval. */
  blockers: string[]
  notes: string[]
}

export type OperationPhase =
  | 'planned'
  | 'copying'
  | 'verified'
  | 'published'
  | 'source_cleanup_pending'
  | 'completed'
  | 'needs_reconciliation'
  | 'failed'

export interface InboxItem {
  id: string
  document_id: string
  title: string
  state: string
  rel_path: string
  mime: string
  size_bytes: number
  available: boolean
  extraction_status: ExtractionStatus
  created_at: string
  proposal: Proposal | null
  operation: { id: string; kind: 'file' | 'undo'; phase: OperationPhase; error: string | null } | null
}

export interface FilingOperation {
  id: string
  library_id: string
  kind: 'file' | 'undo'
  phase: OperationPhase
  error: string | null
  document_id: string
  title: string
  approved_by: string
  from_name: string
  from_path: string
  to_name: string
  to_path: string
  created_at: string
  finished_at: string | null
  can_undo: boolean
}

export interface FilingRule {
  id: string
  library_id: string
  name: string
  position: number
  doc_type: string | null
  dest_source_id: string
  dest_name: string
  template: string
  enabled: boolean
  version: number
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
  language: string | null
  summary: string | null
  /** Metadata fields set by a user; analysis leaves them alone. */
  user_fields: string[]
  analysis_job: string | null
  analysis: {
    model: string
    status: 'complete' | 'invalid_output'
    pages_analyzed: number
    page_count: number
    error: string | null
  } | null
  facts: Fact[]
  mentions: Mention[]
  available: boolean
  locations: { source_name: string; source_kind: string; rel_path: string; state: string }[]
}

export type ReviewStatus = 'suggested' | 'confirmed' | 'rejected'

export interface Fact {
  id: string
  document_id: string
  field: string
  value: string
  currency: string | null
  page: number | null
  quote: string | null
  /** The quote was found in the page text. */
  evidence_found: boolean
  origin: 'model' | 'user'
  review_status: ReviewStatus
}

export interface Mention {
  id: string
  document_id: string
  name: string
  kind: string
  role: string | null
  page: number | null
  quote: string | null
  evidence_found: boolean
  entity_id: string | null
  entity_name: string | null
  entity_status: 'provisional' | 'confirmed' | null
  match_reason: string | null
  review_status: ReviewStatus
}

export interface DocumentTypes {
  types: string[]
  fields: Record<string, { name: string; kind: 'text' | 'date' | 'money' }[]>
  roles: string[]
}

let typesCache: Promise<DocumentTypes> | null = null
/** The document taxonomy and its fields; fetched once per page load. */
export function documentTypes(): Promise<DocumentTypes> {
  typesCache ??= api<DocumentTypes>('GET', '/document-types').catch((e) => {
    typesCache = null
    throw e
  })
  return typesCache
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

export interface Evidence {
  id: string
  document_id: string
  title: string
  page: number
  excerpt: string
}

/**
 * Streams an assistant answer (server-sent events over a POST). Calls `onEvent` for each event
 * in order: started, tool_result, citation, delta, warning, completed or error.
 */
export async function askStream(
  body: { question: string; library_ids?: string[] },
  onEvent: (name: string, data: any) => void,
  signal: AbortSignal,
): Promise<void> {
  let res: Response
  try {
    res = await fetch('/api/v1/ask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrfToken },
      body: JSON.stringify(body),
      signal,
    })
  } catch (e) {
    if (signal.aborted) return
    connected.value = false
    throw new ApiError(0, 'Cannot reach the server.')
  }
  connected.value = true
  if (!res.ok) {
    const problem = await res.json().catch(() => null)
    throw new ApiError(res.status, problem?.detail ?? `${res.status} ${res.statusText}`)
  }
  const reader = res.body!.getReader()
  const decoder = new TextDecoder()
  let buffer = ''
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      buffer += decoder.decode(value, { stream: true })
      let end
      while ((end = buffer.indexOf('\n\n')) >= 0) {
        const block = buffer.slice(0, end)
        buffer = buffer.slice(end + 2)
        let name = ''
        let data = ''
        for (const line of block.split('\n')) {
          if (line.startsWith('event: ')) name = line.slice(7)
          else if (line.startsWith('data: ')) data += line.slice(6)
        }
        if (name && data) onEvent(name, JSON.parse(data))
      }
    }
  } catch (e) {
    if (!signal.aborted) throw e
  }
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
