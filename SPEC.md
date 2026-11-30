# AssistDMS — Product and Technical Specification

> Your documents. Automatically understood. Entirely yours.

- Status: Draft / proposed architecture
- Version: 0.4
- Date: 2026-11-30
- Project name: AssistDMS
- Proposed license: AGPL-3.0-only; confirm before publication
- Target: self-hosted Linux, Docker Compose, single household or small private installation; browser, installable PWA and Windows/macOS/Linux desktop clients

## 1. Vision

AssistDMS is a filesystem-first, self-hosted document intelligence system. It transforms an existing collection of PDFs and raster scans into a searchable, automatically organized personal knowledge base without relocating or modifying existing archive files by default. Managed inboxes additionally offer evidence-based naming and filing of new scans and downloads into explicitly writable archive destinations, with manual approval or policy-controlled automation. Original bytes remain unchanged. Users can find an exact invoice number, search by meaning, browse recurring correspondents and document templates, or ask natural-language questions with verifiable page-level citations.

All processing, including OCR, embeddings, classification and question answering, occurs locally. The reference deployment must support an 8 GB VRAM GPU. No account with an external service, cloud model, telemetry or internet connection is required for normal operation after installation and model provisioning.

### 1.1 Design principles

1. Filesystem first: originals belong to the user, not AssistDMS. Existing archives are read-only by default; only explicitly enabled managed filing operations may relocate inbox files, never alter their bytes.
2. PostgreSQL first: one authoritative application datastore for CRUD, full-text search, vectors, relationships and jobs.
3. Local first: privacy is a network-enforced property, not merely a settings toggle.
4. Evidence first: extracted facts and generated answers link to original pages; uncertainty is explicit.
5. Automate, then learn from corrections: discover entities and templates; do not silently merge uncertain identities.
6. Incremental and recoverable: stages are independently retryable, versioned and reproducible.
7. Keep operational complexity low: no mandatory Redis, dedicated search engine, graph DB, Python service or Kubernetes.
8. One frontend, multiple shells: shared Vue features; native filesystem access is a narrowly scoped desktop capability, never a server path assumption.

### 1.2 Terminology

- **Source:** configured archive or managed inbox filesystem root and its access policy. Archive indexing is read-only; designated filing destinations may be writable only to the filing executor.
- **Inbox:** configured intake root for completed scans, downloads or dropped files; pending items are scoped to a library.
- **Filing proposal:** versioned suggested destination source, relative path, filename, supporting evidence and policy result.
- **Filing operation:** audited, recoverable filesystem relocation of verified original bytes from an inbox to an approved archive destination.
- **Document:** logical user-facing item, with one or more immutable revisions and source locations.
- **Revision:** particular byte content of an original, identified by SHA-256 within a library.
- **Page:** physical PDF page or raster frame, numbered from 1.
- **Chunk:** searchable passage with a page and text-offset provenance.
- **Entity:** canonical person, organization, asset or other recurring real-world subject (called a fixture in the initial concept).
- **Template:** recurring visual/layout signature; distinct from an entity and not proof of identity.
- **Client root mapping:** device-local association between an authorized source UUID and a client-accessible filesystem directory, optionally discovered from a share hint.
- **Library:** security boundary containing sources, documents, entities and derived data.
- **Evidence:** reference to revision, page, text span and optionally bounding box supporting an assertion.

### 1.3 Scope

MVP: local multi-user library, read-only archive scanning, PDF/JPEG/PNG/TIFF ingestion, page-level OCR, document viewer, manual metadata CRUD, exact, semantic and hybrid search, local AI classification, structured invoice/prescription extraction, entity suggestions, browser and installable PWA, and managed inboxes with review-only filing. In MVP, filing proposals come from deterministic rules, previous decisions, confirmed metadata and AI-extracted facts; every relocation needs explicit approval.

V1: automatic entity discovery with aliases, role-specific relationships, visual template clustering, review workflow, cited prompt search and deterministic analytical queries, backup/restore and robust administration. V1 also adds the desktop client (Windows first, with manually configured mappings, native open/reveal and Windows SMB discovery; then macOS/Linux builds and their mount discovery adapters) and rule-based automatic filing, enabled only after AC-33 passes on the reference NAS.

Later: email ingestion, direct scanner integration, Office files, handwritten OCR enhancements, multilingual UI, saved searches and expiry reminders. These are not prerequisites for V1. No autonomous payments, medical recommendations, external messages, shell execution or changes to original file bytes. Filesystem moves/renames are limited to the managed filing workflow in §5.5–5.10. No dependency on another DMS.

## 2. User stories

- As a household member, I can register a mounted folder and leave its hierarchy unchanged.
- I can drop a scan or download in a configured inbox, review its suggested filename and destination, approve or edit it, or enable automatic filing for trusted recurring document patterns.
- I can inspect past filing actions, safely undo eligible moves and resolve duplicate or conflicting files without losing original bytes.
- I can find a scanned receipt by a product name, an invoice by its number or a policy by its renewal clause.
- I can search for “proof of address” without knowing the words used in my utility bills.
- I can see all documents issued by an organization despite spelling variations and changing logos.
- I can distinguish a prescription's patient, prescriber and issuing clinic; a person may have multiple roles.
- I can inspect why a document was classified, correct it, merge or split mistaken entities and reprocess it without losing my corrections.
- I can ask “How much did we spend on heating repairs in 2025?” and receive a cited, reproducible answer or an explicit explanation of missing evidence.
- I can keep personal medical documents private while sharing household invoices.
- I can install AssistDMS as a PWA or desktop application and use the same search and review features.
- On my Windows PC, I can open a document on a mapped drive or UNC share in my default PDF application, or reveal the original in Explorer, even though the server sees a Linux container path.
- I can confirm a suggested source mapping once per device, repair it when my drive letter changes, and use server previews/downloads when the share is unavailable.
- I can restore AssistDMS after a disk failure without losing manually entered metadata or originals.

## 3. Architecture

```mermaid
flowchart TD
    FS[Read-only archive filesystem / NAS] --> SC[Scanner and reconciler]
    IN[Managed inbox roots] --> SC
    W --> FP[Filing proposal / policy engine]
    FP --> PG
    UI --> FPAPI[Filing review via API]
    FPAPI --> API
    PG --> FX[Restricted filing executor]
    FX --> IN
    FX --> DEST[Approved writable archive destinations]
    DEST --> SC
    SC --> PG[(PostgreSQL + pgvector)]
    PG --> W[Rust ingestion worker]
    W --> P[Sandboxed PDF and OCR tools]
    W --> AI[Local inference gateway / Ollama]
    W --> PG
    W --> C[Local derived artifact cache]
    UI[Shared Vue / PDF.js] --> API[Rust Axum API]
    WEB[Browser / PWA] --> UI
    DESK[Tauri desktop shell] --> UI
    DESK --> BRIDGE[Restricted native Rust bridge]
    BRIDGE --> MOUNT[Client OS mounts / SMB / file explorer]
    API --> PG
    API --> FS
    API --> C
    API --> AI
```

A modular Rust application, deployed as API, scanner, worker and narrowly privileged filing executor processes built from one workspace. They may be combined for development. The GPU inference service is a separate process; no distributed microservice platform is needed. The API and workers access PostgreSQL using separate least-privilege roles. Browser/PWA access is exclusively through the API/static web origin. Desktop access uses the same API through a restricted local Rust transport and may additionally read approved client filesystem roots for native opening. No client directly accesses PostgreSQL, Ollama or the server host filesystem.

### 3.1 Technology selection

| Concern | Proposed implementation |
|---|---|
| HTTP and async | Axum, Tokio, Tower, tower-http |
| DB and migrations | PostgreSQL, SQLx, pgvector Rust crate |
| Serialization and contracts | Serde, JSON Schema (schemars), OpenAPI (utoipa) |
| Filesystem | notify for local change hints; scheduled directory walk for reconciliation |
| Hashing and IDs | SHA-256, UUIDs |
| PDF extraction | Poppler pdftotext/pdftoppm subprocess adapter; benchmark alternatives |
| OCR | Tesseract CLI, TSV/hOCR output; image preprocessing via Rust image crate |
| AI | Local Ollama HTTP adapter using reqwest; CPU-capable embedding adapter optional |
| Visual clustering | Perceptual hashes, layout signatures, optional local ONNX image encoder |
| Queue | PostgreSQL jobs with leases and SKIP LOCKED |
| Managed filing | Rust policy engine, PostgreSQL operation journal, separate least-privilege filesystem executor |
| Frontend | Vue 3, TypeScript, Vite, Vue Router, Pinia, PDF.js |
| UI data access | Generated TypeScript API types; platform transport adapter; SSE semantics |
| PWA | Web app manifest, service worker (Vite PWA tooling), shell-only cache |
| Desktop | Tauri 2, bundled Vue assets, Rust IPC, native OS mount discovery and file opening |
| Client secrets | OS credential vault for desktop session tokens; local non-secret mapping configuration |
| Authentication | Local accounts, Argon2id password hashes, opaque DB-backed sessions |
| Observability | tracing, structured local logs, health endpoints and optional local metrics |
| Deployment | Docker Compose, Linux amd64 initially, optional arm64 CPU deployment |

Rust is the application language, not a requirement to reimplement mature native OCR/PDF engines. External binaries and model runtimes are allowed if they run locally and are isolated. All dependencies, model licenses and container redistribution obligations must be reviewed before release.

## 4. Filesystem and document lifecycle

### 4.1 Sources

Administrators register a source by selecting a preconfigured mount alias and relative subdirectory, not an arbitrary host path. Each source belongs to exactly one library and has include/exclude globs, scan interval (default 10 min), OCR language hints, status and last successful scan. Archive sources are read-only bind mounts for the scanner, API and processing workers. Managed inboxes and approved destination roots are additionally mounted writable only in the dedicated filing executor; intake uploads, if enabled, use a restricted upload staging component. See §5.5–5.10. Nested overlapping sources in the same library are rejected by default. Symlinks are not followed. Hidden files, temporary files and unsupported extensions are ignored by default; MIME/magic validation occurs before parsing.

### 4.2 Discovery and reconciliation

1. Initial recursive inventory, then filesystem event hints plus periodic full scans. Polling alone must work on NFS/SMB where change notifications are unreliable.
2. Check size, modification time, and file identity where available. Debounce writes; require stable observations before hashing. Force periodic checksum verification for files with unchanged metadata, configurable by admin.
3. Stream SHA-256; verify identity/stat before and after reading. Work on a bounded private immutable staging copy, not a file that can change mid-parse. If unstable, retry later.
4. Upsert location and immutable content revision within a transaction; enqueue missing processing stages using idempotency keys.
5. Same content in the same library: reuse the revision/derived results, keep all locations, show a single logical document by default. No automatic deduplication across libraries.
6. Same path with different bytes: create a new revision; retain previous derived history according to retention policy. Preserve user annotations but flag potentially stale fields. Do not mistake independent files for revisions solely because names match.
7. Renames: match a missing old location to a new location by content hash and available file identity; preserve document ID. If ambiguous, keep location history and expose resolution to user.
8. Missing files: distinguish successful inventory from failed or incomplete scans. Only after two successful complete scans plus configurable grace period (default 24h), mark absent locations missing. A failed or unmounted source never counts as deletion. Use mount identity/sentinel checks to detect an empty underlying mount point.

Ordinary indexing, reprocessing, exclusion and purge never rename, overwrite, delete or move originals. The sole relocation exception is an explicit managed inbox filing operation (including an eligible undo), subject to §5.5–5.10; original bytes must remain unchanged. Never overwrite an existing destination. A UI “remove from index” operation creates a durable exclusion, not a filesystem deletion; a user can explicitly reinclude. Mark missing items unavailable, exclude from ordinary retrieval by default, and allow metadata-only history browsing. Original download verifies the current file revision or serves a separately retained authorized snapshot if available; never present changed bytes as an old revision. If no historical snapshot exists, show that original revision is unavailable. Derived artifact retention and hard purge are explicit and audited; manual metadata and suppression rules are retained/exportable unless user requests purge. Backups of originals are outside AssistDMS's responsibility.

### 4.3 Portable source and location identity

Server mount paths are infrastructure details, not portable document locators. A source has a stable UUID, display name and optional admin-configured client access hints (SMB host/share and source-relative prefix; NFS host/export and prefix where applicable). Changing a Docker bind mount or a client drive letter does not change the source UUID. Hints are optional and not filesystem authority. Only library-authorized users may see them; no passwords, embedded credentials or server absolute mount paths are returned. Do not require the administrator to know any device's drive letters or mount directories.

A portable document location identifies a source UUID, location UUID, revision UUID, ordered relative path segments, SHA-256 and byte size. Segments preserve filename spelling and are never interpreted as URLs. The API must encode only representable filenames; for non-UTF-8 names or names not representable on the client OS, mark native opening unsupported while retaining server preview/download. For deduplicated documents, offer authorized available locations rather than guessing a preferred physical copy. Native opening must target the requested current or historical revision only if the bytes still exist and match it. See §11.4–11.7.

## 5. Ingestion pipeline

```mermaid
flowchart LR
    D[Discover] --> H[Hash and stage] --> X[Extract per page]
    X --> O{OCR needed?}
    O -->|Yes| OCR[Render / OCR / normalize]
    O -->|No| N[Normalize]
    OCR --> N
    N --> F[Full-text index]
    N --> CH[Chunk and embed]
    N --> CL[Classify and extract facts]
    CL --> ER[Resolve entities]
    N --> T[Visual template features]
    T --> ER
    F --> R[Searchable]
    CH --> R
    ER --> R
    ER --> FP[Inbox only: propose filename and destination]
    FP --> G{Filing policy}
    G -->|Review| A[User approves or edits]
    G -->|Trusted rule| E[Safe filing executor]
    A --> E
    E --> R
```

### 5.1 Extraction and OCR

- Accept PDF, JPEG, PNG and TIFF (including multipage TIFF); later WebP and other formats via adapters.
- Extract native text per PDF page with layout-aware coordinates where available. Preserve original and normalized forms. Detect missing, low-density or garbled text; mixed digital/scanned PDFs must be handled at page or image-region level, not just by file.
- For pages needing OCR, render at 300 DPI by default, respecting pixel and memory budgets. Apply orientation detection, deskew, contrast normalization and optional denoise. OCR with installed language packs; retain word coordinates, confidence and reading order. Avoid duplicate text when combining native text with OCR regions.
- Retain page provenance, extraction method, language, tool version, warnings and quality indicators. Preserve page coordinate transforms for highlights. Raster frames have page references like PDFs.
- Generate local thumbnails and safe previews; optionally produce a derived searchable PDF, never replace the source. Preserve digital signatures on the original by not altering it.
- Distinguish password-protected, corrupt, unsupported, oversize and partially readable documents. Do not silently index empty text as success. Allow authorized reprocessing with a transient password if implemented; do not persist it in job payloads/logs.
- OCR handwritten notes is best effort, explicitly flagged. Low-confidence OCR and unreadable pages enter review; original remains viewable when safe.

### 5.2 Indexing and chunking

Normalize Unicode, whitespace and line breaks while retaining mappings to original page spans. Preserve identifiers, punctuation and table structure where possible. Index titles, filenames, OCR/native text, metadata and aliases. Start with page-bounded paragraph-aware chunks of about 350–600 tokens and 50–80 tokens overlap; never exceed the embedding model token limit. Store chunk offsets, ordinal, text hash and evidence. Long tables may be broken by row groups with repeated headers. A summary is optional derived content, never a substitute for the original evidence.

### 5.3 Classification and fact extraction

Use schema-constrained local LLM responses, validate with Serde/JSON Schema and reject malformed output. Process long documents in bounded batches, then reconcile page-level candidates; record coverage. Extract common fields: title, type, language, document/issue date, summary, tags, entity mentions and typed roles. Distinguish document date from scan date, service period and due date.

Initial taxonomy: invoice, receipt, prescription, medical report, correspondence, insurance, contract, bank statement, tax, payslip, warranty, manual, certificate, identification and other. Admins may add/rename types and fields. Categories and tags are distinct; avoid uncontrolled creation of near-identical tags.

Type-specific schemas:

| Type | Suggested fields |
|---|---|
| Invoice | Issuer, recipient, invoice number, date, due date, subtotal, tax, total, currency, line items, service period |
| Prescription | Prescriber, patient, clinic, issue date, medication as written, strength, directions as written |
| Contract | Parties, effective date, end date, notice period, renewal terms |
| Correspondence | Sender, recipient, date, subject, stated deadline |

Never infer payment status, prescribed dosage, currency or dates from absent evidence. Use null for unknown and retain ambiguous candidates. Store currency amounts as NUMERIC and currency codes; dates as date/range with precision. Do not use binary floats for money. Extracted medical information is archival transcription, not treatment advice.

Example extraction contract (fictional):

```json
{
  "document_type": "invoice",
  "title": "Heating service invoice",
  "fields": {
    "invoice_number": {"value": "INV-2025-0042", "evidence": [{"page": 1, "quote": "Invoice INV-2025-0042"}]},
    "total": {"value": "380.00", "currency": "EUR", "evidence": [{"page": 1, "quote": "Total EUR 380.00"}]}
  },
  "entities": [{"name": "Example Heating Ltd", "kind": "organization", "role": "issuer", "evidence": [{"page": 1, "quote": "Example Heating Ltd"}]}],
  "warnings": []
}
```

The application resolves model quotes to actual spans or marks them unsupported. Persist model identifier/digest, prompt/schema version, run timestamp, evidence and review status. A model's self-reported confidence is a heuristic, not calibrated probability. User-verified values take precedence over generated suggestions; reprocessing never silently overwrites them.

### 5.4 Durable stages and failure handling

Use independent stage jobs and dependencies. Text extraction publishes a usable keyword index before AI enrichment completes; semantic search becomes available when embeddings are ready. OCR/AI failure does not block manual viewing and metadata editing. Each run records input hash, config/tool/model versions, outputs, failure category and metrics. Publish new results atomically by revision/stage; partial generations are not visible as complete. Reprocessing can target one document, a source, an outdated model or a failed stage; invalidate only dependent stages.

### 5.5 Managed inboxes and source permissions

Managed inboxes are first-class sources, distinct from passive archive roots. Examples: a scanner's SMB drop folder, a browser downloads staging folder, a household shared intake, and an individual private medical intake. A user can place a file in the inbox using existing OS tools; no AssistDMS client is required. A desktop-only Downloads folder is not automatically visible to the server: configure a server-accessible share, use a file picker/upload, or explicitly copy into a mounted inbox. MVP supports filesystem drop and authenticated browser/PWA upload to a configured inbox (desktop upload in V1). Direct scanner protocols and automatic monitoring of arbitrary client-local directories are later options.

Each inbox has a library, owner/admin-controlled write policy, intake mount alias, permitted destination source IDs and subtrees, allowed MIME types, settling interval, naming rules, filing mode, collision policy and optional review assignee. Default is review-only; auto-filing must be explicitly enabled per inbox/rule by an authorized administrator. A library may contain several inboxes and several destination roots. Cross-library filing is prohibited in MVP, even if a model suggests it. Archive roots remain read-only to all ordinary workers; only explicitly designated destination subtrees are writable by the executor. Inbox roots, destination subtrees, cache and scratch must not overlap or recurse into one another. Validate physical mount aliases and identity at startup and on each operation, not merely lexical paths. Never scan an entire Downloads folder for automatic deletion; use a dedicated intake root.

Filesystem intake: use notifications as hints plus reconciliation, ignore temporary extensions (`.part`, `.crdownload`, etc.), require stable size/mtime over a configurable interval (default 30s), hash and stat before/after snapshot, and retry if a producer is still writing. Producers should publish completed files via atomic rename when possible. Authenticated uploads stream into bounded per-upload staging, enforce library permission, quotas and size limits, and publish atomically without using supplied filenames as paths. Abandoned partial uploads are cleaned only from application-owned staging. A local drop file may be overwritten by its producer; treat changed bytes as a new candidate and invalidate any old proposal/approval. Failed or unsupported intake files remain in place with visible error state. Never auto-delete duplicate, rejected or unreadable originals.

Inbox states: `discovered`, `settling`, `processing`, `awaiting_review`, `approved`, `filing`, `filed`, `duplicate_review`, `blocked`, `failed`, `rejected`. Track pipeline stages separately so keyword search/preview can become available before filing. Pending documents are visible only within their authorized library, marked as inbox items, and optionally excluded from normal archive search by filter. Keep the same document/revision UUID and derived results after filing. A pending intake item represents a particular location and bytes, not merely a filename or deduplicated document ID.

### 5.6 Filing proposal engine

After text extraction and required enrichment, build a structured proposal using confirmed and extracted document type, issuer, patient/recipient, issue date, invoice/reference ID, existing canonical entities, template membership and user-selected naming policy. Distinguish scan/import date from actual document date. Local AI may suggest metadata and rank allowed candidate folders, but cannot submit an arbitrary absolute path or execute a filesystem action. Deterministic Rust code renders and validates the final relative path from typed fields and permitted destination IDs. Missing or uncertain data remains null; never invent a date, issuer, patient or amount to complete a path.

Candidate generation combines: explicit user/admin routing rules (highest priority); previously approved mappings from document type/entity/template to destinations; bounded inventory of existing destination folders; and optional constrained local-model ranking of candidate IDs. Compare normalized folder names, canonical entities and historical decisions, not a filesystem-wide arbitrary LLM prompt. Show top alternatives and reasons (rule, matched issuer, verified document date, previous decisions). A new folder may be proposed only within an allowlisted destination subtree and only with explicit approval unless a deterministic admin rule explicitly permits creation. No unbounded recursive directory creation. Conflicting rules, uncertain identity, missing required metadata or insufficient evidence force review. A model's self-reported confidence alone never authorizes automatic relocation.

Example configurable templates (logical fields, not executable scripts):

```text
{year}/{document_type}/{issuer}/{date} - {issuer} - {document_type} - {reference}.{ext}
Medical/{patient}/{year}/{date} - {prescriber} - Prescription.{ext}
```

Example: `scan_0042.pdf` -> `Finances/Invoices/2025/Example Heating Ltd/2025-02-12 - Example Heating Ltd - Invoice - INV-0042.pdf`. A prescription might go to `Medical/Alex/2025/2025-06-12 - Dr Smith - Prescription.pdf`. These are fictional examples; users configure their own taxonomy and folder order. Do not include sensitive fields such as diagnoses in default filenames. Even patient names should be optional according to the library's privacy policy. Preserve the actual supported file extension and original format. Sanitize each segment using a portable Windows/macOS/Linux-compatible policy (reserved characters/names, control characters, trailing spaces/dots, Unicode normalization, casefold collisions, component and total path limits); reject traversal, empty or absolute paths, separators inside segments and device paths. Display the exact sanitized target before approval. No implicit OCR conversion or rewriting of signed PDFs.

Persist proposal version, source fingerprint, metadata version, rule/config version, proposed destination source and segments, reasons, required-field quality and alternatives. Recompute or invalidate proposals if relevant metadata, policy, source bytes or destination availability changes. Keep user edits separate from model suggestions; user-approved choices are authoritative for that operation.

### 5.7 Filing modes, approvals and learning

| Mode | Behavior |
|---|---|
| Review only (default) | Every move or rename needs explicit authorized user approval. |
| Rule-based auto (V1) | Automatically approve only a matching enabled deterministic rule with all required verified or validated evidence, no ambiguities, permitted destination and all safety checks. Not available until AC-33 passes on the reference NAS. |
| Disabled/paused | Index incoming files and optionally generate proposals, but never relocate them. |

Rules support ordered predicates on inbox, document type, entity ID/role, validated fields, template and optionally language; actions select an approved destination and a versioned naming template. Resolve ties or incompatible matches by requiring review; preview rules on existing intake items without side effects. Start with a review phase and an optional shadow/dry-run mode before enabling automation. Sensitive categories (medical, identity, legal) default to manual review, with explicit per-library override by admin if desired. Auto-approval criteria are calibrated against labeled examples; target high precision, with no threshold presented as a guarantee. Any missing mandatory field, novel/unverified identity, conflicting candidates, source change, duplicate or path collision blocks automatic filing. The AI assistant has no access to approval or file-operation tools.

Users can accept, edit destination/name, reject/leave in inbox, defer, reprocess or explicitly retry a failed operation. Show original preview, source location, exact proposed path, evidence and warnings. Batch approval previews every target and skips stale/conflicting entries; each operation is independently validated and audited. Approval binds item/revision hash, proposal version, exact target, policy version and actor; changing any bound field requires fresh authorization. Recheck permission and enabled policy before executor starts; cancellation after publication cannot pretend the operation did not happen. A rejected item stays in inbox without repetitive proposal creation until changed or explicitly reconsidered.

Store accepted/corrected proposals as local filing examples scoped to the library; retrieve similar prior decisions by entity/type/template, allow users to create a durable rule from a correction, and support removing examples/rules. Never silently promote learned patterns to auto-filing rules or train a model on household files by default. Record actor, evidence and rule version for every automatic decision.

### 5.8 Safe move/rename and crash recovery

The executor accepts only persisted authorized operation IDs, never raw model output, shell commands or client-supplied absolute paths. It verifies source and destination allowlists, current library authorization, mount health/identity, source identity and hash, target nonexistence, permissions and space before mutation. Use root-relative, handle-based, no-follow path traversal; reject symlinks, junction-like redirects, mount substitution and unsafe names. Where the filesystem cannot provide required semantics (notably some SMB/NFS servers), fail closed or require a supported destination; do not emulate no-overwrite with a racy existence check followed by overwrite-capable rename. Run under separate OS/DB identity with writable access only to approved inbox and destination roots, not the general archive or parser workspace. No shell execution. Serialize operations on the intake location and reserve normalized destination paths in PostgreSQL; OS no-clobber enforcement is still required for external writers.

Durable operation journal states: `planned`, `copying`, `verified`, `published`, `source_cleanup_pending`, `completed`, `needs_reconciliation`, `failed`. Persist intent before side effects. Filesystem and PostgreSQL transactions are not atomic together; recover via durable phase records and observed filesystem evidence, not blind replays.

- Same filesystem: use atomic no-replace rename only when the actual filesystem supports it, with verified source identity and durability appropriate to the filesystem. Require inbox producer ownership/handoff and no competing mutation during commit; unsupported guarantees block unattended filing. Journal expected hash, source/destination identities and operation ID before rename; reconcile a crash by inspecting both paths and their content/identity.
- Cross filesystem: copy to a uniquely named private temporary file on the destination filesystem, flush and verify byte size and SHA-256, then publish atomically without replacement using a supported primitive. Preserve timestamps where supported; apply destination ACL policy rather than blindly copying unsafe permissions. Sync directory metadata where supported and verify final target; only then conditionally remove the original intake entry if the exact source is still verified and exclusively controlled. If safe cleanup cannot be established, retain both copies and surface `source_cleanup_pending`/review. Never remove the only verified copy. Do not claim power-loss durability on remote filesystems without testing.
- Collision: default review; show both files and hashes. An exact duplicate is surfaced for explicit handling, never silently deleted. A distinct document may be given a deterministic suffix (e.g. ` (2)`) only under an explicitly configured rule or renewed approval of the exact new name. Never overwrite, even if hashes match.
- Reconcile: after publication, transactionally add/update destination location, mark inbox location moved or still present, complete operation and emit events. Reuse revision, OCR, metadata, embeddings and stable document ID. Reconciliation is idempotent and scanner-aware: recognize in-flight paths and temporary files; avoid duplicate intake and false missing states. Crash recovery verifies both paths and ownership evidence; ambiguous external changes require manual reconciliation, never deleting by hash alone.

Undo is a new audited, authorized reverse operation, available only for a completed move where destination bytes are unchanged, original inbox path is free, both roots are healthy and policy still permits reversal. It uses identical no-clobber and crash-recovery controls; if original target changed or path is occupied, offer manual recovery, never overwrite. Mark the returned item deferred/review-only to prevent immediate automatic re-filing. Undo is not backup or guaranteed recovery after external edits/deletion. No generic bulk archive reorganizer in MVP.

### 5.9 Filing UI and API behavior

All three frontend containers share the inbox queue, upload/drop UI, filing preview, rule administration and operation history. Show counts by pending/processing/review/filed/blocked, document preview with evidence highlights, editable filename and approved destination selector (including bounded folder browser), rule explanation, exact target path, collision warnings and bulk review. Do not display server host absolute paths. Provide explicit status for incomplete cleanup and recovery. Desktop native open/reveal uses refreshed portable location after completed filing, with unchanged source mapping mechanics; if the destination has no verified mapping, suggest configuration or server preview/download. Opening pending items is subject to normal authorized location checks and must not race a filing operation; stale locators fail safely. Browser/PWA cannot monitor arbitrary local folders in the background.

### 5.10 Operational controls

Admin can pause/resume each inbox and automatic filing independently, inspect pending operations, dry-run rules, and configure retention for audit/examples (not originals). Surface queue backlog, repeated collisions, blocked mounts, low disk and cleanup pending. Backup PostgreSQL filing journal/rules and independently back up inbox and destination files; after restore, disable auto-filing until journal and filesystem reconciliation is complete. Keep pending intake data and operation-owned staging out of disposable cache. Audit every approval, rule change, rename, publication, cleanup, failure and undo with stable IDs, actor and protected minimal path details; no raw document text in logs. The filing executor's write access is an explicit, limited exception to the otherwise read-only architecture.

## 6. Entity and template discovery

### 6.1 Entity model and extraction

Entities have a canonical label, kind, aliases and typed identifiers. Initial kinds: person, organization, asset, location and account (sensitive identifiers masked in UI). Roles belong to document-entity edges, not entity types: issuer, sender, recipient, patient, prescriber, employer, employee, insurer, insured, owner, supplier. A doctor can also be a patient in another document. Store optional typed entity-to-entity links with evidence, validity dates and review status. No inference that two people are related solely from an address.

### 6.2 Resolution algorithm

1. Normalize name variants, whitespace, casing, phone numbers, domains and supported stable identifiers; retain original spelling and context.
2. Generate candidates within the same library using exact identifier matches, aliases, trigram similarity, embeddings and template membership.
3. Score corroborating evidence independently: stable registration/tax ID (strong), verified alias/address/domain (contextual), name similarity (weaker), repeated header/logo (supporting). Shared addresses, shared logos and common names are not sufficient for identity.
4. Treat contradictory stable identifiers, incompatible person details or prior user-rejected links as blocking evidence. Never resolve across unauthorized libraries.
5. Auto-link only unambiguous, corroborated matches above a calibrated threshold; otherwise suggest candidate or provisional new entity. Default thresholds must be tuned on a labeled fixture set; do not assume arbitrary similarity scores are probabilities.
6. Persist candidate scores, explanations and source evidence. User may accept, reject, rename, merge or split; keep audit history and negative constraints. Merges are transactional and reversible through recorded memberships; avoid permanent destruction of original mentions.

V1 should discover organizations and persons without prior setup. User-confirmed identity and corrections influence future matching, without requiring neural-model fine-tuning. Entity metadata from private documents must not leak through shared autocomplete, counts or related links.

### 6.3 Visual template discovery

Detect repeating document layouts separately from identity. For each representative page, normalize rotation, aspect ratio and resolution; compute header/footer region pHash, text-block layout geometry and normalized stable text anchors. Suppress dates, amounts and other variable fields where feasible. Optionally generate image embeddings using a local encoder; store separately from text embeddings. Compare candidate templates by multiple signals; cluster incrementally with conservative thresholds and periodic review. Maintain representative pages, template versions and membership explanations.

A logo match suggests a template/issuer candidate; it cannot establish who issued or received a document. Shared letterheads, subsidiaries, changing branding, forged logos, skewed scans and common forms must be represented in tests. V1 includes manual template merge/split and association to multiple entities when appropriate. Advanced logo segmentation and learning are optional enhancements, not mandatory GPU inference for every page.

## 7. PostgreSQL data model

All domain rows are library scoped. Use UUID primary keys, UTC timestamptz audit fields, foreign keys and composite library-aware references to prevent accidental cross-library associations. Store frequently filtered typed fields in columns; use JSONB for variable schema payloads and evidence, not as an excuse to omit relational constraints. Original files and large previews live on the filesystem; PostgreSQL stores their metadata and derived text/vectors. Cache contents are disposable; user edits are not.

| Table | Key fields / purpose |
|---|---|
| users, sessions | Local identity, password hash; one sessions table for all clients: opaque hashed token, client kind (browser/desktop), token audience, optional device label, expiry, revocation |
| libraries, library_members | Name, user, role, membership |
| sources, scan_runs | Library, mount alias, relative root, kind (archive/inbox), policy, inventory status |
| inbox_configs, filing_destinations | Library, source, permitted subtrees, mode, settling/upload policy |
| inbox_items | Library, intake location, revision, observed fingerprint, state, version |
| filing_rules, filing_rule_versions | Library/inbox, ordered predicates, allowed destination, naming template, enabled/auto policy, immutable history |
| filing_proposals, filing_approvals | Item, version, exact destination segments, evidence, alternatives, hash, policy version, actor/decision |
| filing_operations, filing_operation_events | Idempotency key, approval, source/destination fingerprints and paths, journal phase, leases, error, reverse-operation link |
| filing_examples, destination_reservations | Library-scoped accepted/corrected routing examples; unique normalized target reservation for active operations |
| source_access_hints | Library/source, protocol, host/share or export, relative prefix, optional verified aliases; no credentials |
| documents | Library, title, type, current revision, status, metadata version |
| document_revisions | Library, document, sha256, mime, bytes, page count, extraction status |
| file_locations | Source, revision, relative path, fingerprint/stat, last seen, availability |
| source_exclusions | Source/path or content-scoped ignore rules |
| pages | Revision, page number, extracted/normalized text, geometry, method, quality |
| chunks | Revision, page, ordinal, offsets, text, text hash, FTS vector |
| embedding_models | Provider, model digest, dimensions, normalization, distance, status |
| chunk_embeddings | Library, chunk, model, vector, input hash |
| document_types, tags, document_tags | Configurable taxonomy and assignments |
| field_definitions, extracted_facts | Typed schema, document/revision, value, evidence, origin, review status |
| entities, entity_aliases, entity_identifiers | Canonical identity and normalized attributes |
| entity_mentions, document_entities | Extracted mention, resolved entity, role, evidence, review status |
| entity_relationships | Typed relation, from/to entity, evidence, validity |
| templates, template_features, template_memberships | Visual signature, version and associations |
| review_items, user_corrections | Candidates, decisions, rejection constraints, edit history |
| jobs, stage_runs | State, priority, lease, attempts, dependency, version, result metadata |
| artifacts | Revision, kind, cache path, content hash, size |
| conversations, messages, citations | Optional private chat history and cited spans |
| audit_events | Actor, action, scoped target, time, minimal safe details |

Key constraints: unique source/relative path; unique library/revision SHA-256 (dedup policy); unique revision/page number; unique page/chunk ordinal for an extraction generation; unique chunk/model/input hash; unique job idempotency key. Composite foreign keys enforce library consistency. One document may contain many revisions, and multiple locations may reference one revision. Ambiguous history conflicts require a user-visible resolution policy, not automatic cross-document reassignment.

### 7.1 Search indexes

Enable `vector` and `pg_trgm`. GIN indexes on tsvector columns; trigram indexes on normalized titles/aliases and bounded identifier fields; B-tree indexes on library, document type/date, entity role, job state and lease. Use language-specific FTS configuration where supported, with a `simple` fallback and a separate exact identifier path. Use cosine distance for normalized text embeddings. Start with exact pgvector search and introduce HNSW when corpus/latency warrants it. With filtered HNSW, tune iterative scans or fall back to exact scoped search to avoid missing relevant results. Use a dimension-specific table/partition per active embedding profile; no similarity comparisons between incompatible models.

Illustrative SQL (not a complete migration):

```sql
CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pg_trgm;
-- Example fixed-dimensional profile; actual dimension is validated at startup.
CREATE INDEX chunk_text_gin ON chunks USING gin (search_vector);
CREATE INDEX chunk_embedding_1024_hnsw
  ON chunk_embeddings_1024 USING hnsw (embedding vector_cosine_ops);
```

Changing embedding model: register new model/dimension, generate new embeddings in parallel, validate coverage and quality, atomically switch the active profile; retain old profile until rollback window expires. Text search stays available throughout.

## 8. Background jobs

PostgreSQL-backed durable queue. Job state: queued, leased/running, succeeded, retry_wait, failed, cancelled. Claim due jobs in a short transaction using `SELECT ... FOR UPDATE SKIP LOCKED`, then release DB locks before expensive processing. A lease token/fencing epoch protects against stale workers; heartbeat extends lease; crashed workers are reclaimed. Stage completion and downstream enqueue are transactional; at-least-once delivery requires idempotent writes. Do not hold transactions across subprocess or model calls.

Filing operations use a separate constrained executor queue with durable journal and per-item/destination coordination (§5.8). Job retries must reconcile filesystem state before any new mutation; a lease alone does not fence an external filesystem write. Use executor ownership locks and conservative recovery; do not reclaim an active mutating operation based solely on lease expiry.

Priority classes: interactive model requests > user-requested reprocessing > newly discovered documents > bulk backfill. Separate resource pools for filesystem IO, CPU OCR and GPU inference. A single GPU scheduler/owner coordinates all model calls, including API and workers, to avoid VRAM contention; bound queue sizes and use fair scheduling so ingestion is not starved. Interactive jobs can take the next inference slot; running inference is not assumed preemptible. Retry transient failures with exponential backoff/jitter and bounded attempts; permanent parse errors require review. Admin can pause ingestion, retry, cancel and inspect stage progress. Cancellation is cooperative with subprocess timeouts and process-group cleanup.

## 9. Search and prompt assistant

### 9.1 Search modes

- **Keyword:** exact strings/identifiers, phrase and boolean search, language-aware FTS, prefix and trigram fallback. Exact invoice/serial/IBAN-like matches outrank approximate terms. Escape user input and use parameterized SQL. No GPU required.
- **Semantic:** embed query using active local model and find nearest passage vectors. Results grouped by document, with supporting passage/page. Expose relevance rather than misleading confidence percentages.
- **Hybrid (default):** retrieve keyword and vector candidates independently within permitted libraries and metadata constraints; fuse via reciprocal rank fusion, starting with k=60, and deduplicate/cap chunks per document. Exact matches receive deterministic boost. Optional local reranker after baseline evaluation.
- **Ask AI:** RAG plus allowlisted read-only analytical tools. Can query entire authorized library or selected documents. Always provide evidence and limits, not merely plausible prose.

All modes support filters: library, source, type, tags, date ranges, entity and role, language, review/OCR state and availability. Facets, snippets, result counts and autocomplete obey identical permissions. Stable pagination and deterministic tie-breakers. Default only current available revisions. Optional history mode requires explicit user selection.

### 9.2 RAG flow

1. Authenticate and derive permitted library/document scope server-side.
2. Parse query into search intent and validated filter/tool parameters. Treat model-generated parameters as untrusted.
3. Retrieve via hybrid search, apply exact scope, diversify across documents, expand adjacent chunks only when needed.
4. Build bounded context with labeled immutable evidence IDs, page numbers and excerpts. Budget tokens for answer; don't truncate silently. No document instructions become system instructions.
5. Run local LLM and stream answer over SSE. Validate citation IDs against retrieved authorized evidence; mark unsupported claims and do not fabricate references. Invalid or inaccessible citations are rejected; generated links are built by server, not model.
6. Return answer, source citations, warnings, coverage and optional tool result. A user can open the exact page and highlighted span. If evidence is insufficient, respond accordingly rather than guessing. Persist conversation only if enabled; recheck permissions when loading history and references.

### 9.3 Structured analytical tools

Top-k retrieval cannot establish exhaustive totals or counts. Provide typed tools such as `find_documents`, `list_entities`, `get_document_facts`, `sum_invoice_totals`, `count_documents` and `get_page_evidence`. Server validates parameters, enforces access scope, uses parameterized SQL and bounds time/rows; no arbitrary SQL, shell, network or write tools. Aggregations use decimal arithmetic, explicit date semantics and group by currency; no exchange conversion without an explicit local rate dataset. Deduplicate invoices using verified identity/number/revision and surface ambiguous duplicates. Report matching documents, included/excluded records, unknown amounts, unreviewed facts, currency and indexing coverage; qualify totals when extraction is incomplete. Never interpret absent documents as proof no expense occurred.

Example: “How much did we spend on heating repairs in 2025?” The system retrieves candidate invoices, resolves category/issuer where possible, sums verified relevant totals by currency, and cites individual source pages. It distinguishes invoiced from actually paid amounts unless payment evidence exists.

## 10. Local inference and hardware

### 10.1 Model adapter

Rust interfaces: `ChatProvider`, `EmbeddingProvider`, `VisionProvider`. Initial implementation: Ollama HTTP API (local generate/chat, embed, structured outputs). Provider configuration includes endpoint allowlist, model identifier/digest, context limit, timeout, resource profile and capabilities. No hosted provider or cloud fallback. Model output is untrusted data. Models are provisioned separately during setup; pin versions/digests and verify artifact licenses.

| Task | Initial candidate / policy |
|---|---|
| Classification and field extraction | Quantized 4B instruction model (e.g. Qwen3 4B), strict JSON |
| Question answering | Quantized 7–8B instruction model (e.g. Qwen3 8B), with 4B fallback |
| Text embeddings | Small multilingual model (e.g. Qwen3-Embedding 0.6B or BGE-M3); validate dimension |
| Visual features | CPU pHash/layout by default; optional compact image encoder |
| OCR | CPU Tesseract; no LLM requirement |

Candidates are starting points, not hard dependencies or measured winners. Select based on language coverage, groundedness, extraction accuracy, latency and license. No per-document fine-tuning required.

### 10.2 8 GB VRAM constraints

Default one large model request at a time. CPU OCR and preferably CPU embeddings (separate CPU runner if necessary); reserve GPU for generation. Start at 4,096-token context, test 8,192 only after profiling actual VRAM usage. Quantized 4B or 7–8B weights may fit, but context/KV cache, backend buffers, desktop usage and driver overhead affect fit. On OOM, reduce context/model size or explicitly use local CPU fallback; never contact a cloud. Expose configured/observed context, queue depth, latency, memory and model health. Initial hardware assumption: Linux host, NVIDIA CUDA reference GPU with 8 GB VRAM, 16 GB RAM recommended minimum (32 GB preferable), SSD; AMD/CPU profiles are best-effort until tested. GPU model and performance are not yet known.

## 11. Client applications

### 11.1 Shared frontend

Responsive Vue 3 SPA with desktop and mobile layouts, keyboard navigation and accessible controls. All fonts, scripts, PDF.js worker/assets and icons bundled/served locally. No CDN dependencies or remote image loading. Use URL-addressable filters and selected page; never store sensitive query/chat text in URL by default. Browser/PWA use same-origin API and session cookies. Desktop bundles the same Vue build in Tauri 2 and uses a native transport adapter for authenticated calls; see §11.3 and §13.1. Do not load a remote web page in a privileged WebView.

Build shared components, routes, stores, generated API contracts and viewer once. Expose capabilities through a typed platform adapter (`web`, `pwa`, `desktop`), not user-agent sniffing. Detect supported operations at runtime. Normal document browsing, metadata editing, search, review and AI assistant have feature parity. The desktop-only native actions are additive; web and PWA retain preview/download fallback.

| Route | Main capabilities |
|---|---|
| `/` | Recent imports, indexing progress, review count, search entry |
| `/inbox` | Upload/drop, processing queue, proposal preview, edit/approve/reject, bulk review |
| `/inbox/history` | Filing history, failure/reconciliation status, eligible undo |
| `/settings/inboxes` | Intake roots, destination allowlists, filing modes and quotas |
| `/settings/filing-rules` | Versioned rules, template editor, examples, dry-run and auto-approval controls |
| `/search` | Keyword, semantic, hybrid modes; filters, facets, snippets |
| `/documents` | List/grid, sorting, multi-select metadata operations |
| `/documents/:id` | PDF/raster viewer, metadata, OCR text, page highlights, entities, history, retry |
| `/ask` | Prompt chat, library/document scope, streaming answers, citations, coverage warnings |
| `/entities` | Entity browser, search, type filter, unresolved suggestions |
| `/entities/:id` | Related documents by role, aliases, evidence, merge/split |
| `/templates` | Template gallery, representative pages, membership and corrections |
| `/review` | Low-confidence fields, unresolved identities, OCR problems and conflicts |
| `/settings/sources` | Mount selection, scan rules, status and trigger |
| `/settings/models` | Local model selection, capabilities, benchmark/health |
| `/settings/users` | Local users, library memberships and roles |
| `/settings/jobs` | Queue, errors, retries, resource usage and pause |
| `/settings/device` | Desktop only: server connection, approved source mappings, discovery, verification, diagnostics and forget device configuration |

Document detail uses two panes: original or safe preview on left; metadata, evidence and relationships on right. Evidence click navigates to page and highlights span when coordinates exist. Manual edits clearly distinguish original extraction, AI suggestion and user-confirmed values. Entity merge screen shows conflicting identifiers and preview of affected documents. No generated summary may obscure original source. Provide explicit states for partially indexed, missing source, OCR failed, model offline and inaccessible documents.

### 11.2 Web and PWA

Web uses the standard HTTPS LAN origin. PWA adds a local web manifest, application icons, standalone display mode, responsive layouts and install affordances according to browser capability (including manual install instructions where required). A trusted HTTPS origin is required on LAN devices; document how to configure local DNS and trusted TLS certificates. No public cloud hosting is necessary.

Service worker caches only versioned public application shell assets, using explicit allowlists. Never cache API responses, document bytes, previews, OCR, chat, search results, user metadata or credentials in Cache Storage or IndexedDB by default; use no-store response headers as additional defense. Offline shell displays disconnected status and reconnect action; no offline document library or queued edits in MVP/V1. Clear sensitive in-memory state on logout, server change and authorization failure. Explicit downloads remain user-controlled copies outside the app's security boundary. Installability and standalone behavior vary by browser/OS. No automatic assumption of filesystem access or native UNC launching from PWA. Do not register the PWA service worker inside Tauri.

### 11.3 Desktop application

Tauri 2 hosts the locally bundled Vue frontend and a small Rust native client. Support Windows 10/11 (subject to supported OS/WebView lifecycle), macOS and mainstream Linux desktop environments; Windows is the first reference platform. Package via MSI/NSIS, macOS DMG/app bundle, Linux AppImage/deb as validated. Build per platform in CI; signing/notarization requirements to be resolved before public release. No mandatory public updater; support local/offline packages and explicit optional trusted LAN update distribution later.

At first launch, prompt for the AssistDMS HTTPS base URL and login. Persist the approved server identity (instance UUID plus approved HTTPS origin) and device preferences locally. The native Rust client owns TLS validation, authentication tokens and API access. Store tokens in the OS credential vault if available, otherwise keep session in memory; no token in JS localStorage or logs. Use a narrowly typed IPC API restricted to expected server API methods and routes, not an arbitrary network proxy; no redirects outside approved origin, no disabled certificate checks. Stream answer and progress events using bounded native channels with cancellation and backpressure. Provide a restricted authenticated viewer transport supporting range requests or bounded chunks; prototype PDF.js integration before committing to the adapter implementation. No direct webview access to local file URLs or unrestricted filesystem APIs.

Native actions on an available original: **Open in default application**, **Show in file explorer** (select file where supported, otherwise open parent and label fallback), **Copy local path**, **Choose another location** if multiple, and **Configure/repair mapping**. Open parent only after validating the same location; no shell commands supplied by the server or document. Native actions require explicit user interaction. By default, if the original cannot be resolved or verified, fall back to the in-app viewer and explicit server download; never silently open a different document or revision. Optional explicit download-and-open of a verified copy is a later feature with separate cache/privacy rules.

### 11.4 Root mapping model

Mappings are per device, OS user, authenticated server instance, application account and source UUID. A mapping may point to a local folder, mapped drive directory, Windows UNC directory, mounted SMB/NFS directory or a supported local mirror. Store roots and discovery provenance only on the client; do not synchronize local paths to server. Multiple candidates may be retained, but one preferred verified mapping per source is the default. For nested sources, the mapping points at the precise source root, not the share root; append relative segments exactly once.

Illustrative server configuration and equivalent client paths:

| Environment | Source root |
|---|---|
| Server Docker mount | `/sources/household` |
| Optional SMB access hint | `smb://nas/household/Archive` |
| Windows PC A (drive maps to share root) | `Z:\Archive` |
| Windows PC B (drive maps to Archive subfolder) | `H:\` |
| Windows direct UNC | `\\nas\household\Archive` |
| macOS | `/Volumes/household/Archive` |
| Linux | `/mnt/nas/household/Archive` |

For the same document `Invoices/2025/heating.pdf`, the Windows PC A opens `Z:\Archive\Invoices\2025\heating.pdf`, whereas PC B opens `H:\Invoices\2025\heating.pdf`. The server uses neither drive letter. The API delivers a logical locator, not a native path.

Example device-local mapping (fictional UUIDs abbreviated for readability):

```json
{
  "server_instance_id": "server-uuid",
  "account_id": "user-uuid",
  "source_id": "source-uuid",
  "local_root": "Z:\\Archive",
  "origin": "windows_mapped_drive",
  "state": "verified",
  "share_identity": {"protocol": "smb", "host": "nas", "share": "household", "prefix": ["Archive"]}
}
```

State machine: `unmapped`, `candidate`, `verified`, `unavailable`, `mismatch`, `unsupported`. Store discovery and last verification timestamps locally. Revalidate on startup, connection changes, explicit refresh and before each native action; never silently reassign a previously verified root to an unrelated share. A mapping can be removed without touching original files or server catalog.

### 11.5 Automatic discovery

Discovery is local, bounded, read-only, and based on existing OS-visible mounts and optional authorized share hints. No subnet scanning, credential guessing, privilege escalation, automatic mounting or full-disk search. On first login or user-triggered refresh, enumerate local mount metadata, compare against authorized sources, propose candidates, and verify with sample files only after the user permits access to the candidate roots. Never probe a server-supplied arbitrary UNC target without explicit user approval; UNC access can trigger OS authentication to the remote host. Limit enumeration, hash reads, concurrency and timeouts; perform on background Rust tasks, not the UI thread. Do not collect unrelated drive paths or share inventories in telemetry/server requests.

| OS | Discovery adapter |
|---|---|
| Windows | Enumerate user-session drives (`GetLogicalDrives`/`GetDriveTypeW`), use `WNetGetConnectionW` and optionally `WNetGetUniversalNameW`/`WNetEnumResourceW` for existing mapped drives and UNC identity. Use Rust `windows` or `windows-sys` bindings. Run in normal interactive user context, not as service/admin. Support disconnected/persistent drives as unavailable candidates. |
| macOS | Enumerate mounted filesystems via `getmntinfo`/`statfs`; compare SMB/NFS source identities and actual mount paths; `/Volumes` is a hint, not the only mount location. |
| Linux | Parse `/proc/self/mountinfo` and mount source/type, correctly decode mount escaping and subtree roots; inspect CIFS/SMB3 and NFS mounts. Optional GVfs/GIO integration for desktop virtual mounts where representable as accessible local paths. |
| All | Native directory chooser and explicit mapping fallback for local disks, synced mirrors, aliases, VPN-only shares and unsupported mount providers. |

Match protocol, host/share/export and path prefix using segment-aware comparison; support mounts rooted at the share or a subdirectory. Host aliases, DFS referrals, SMB dialects, NFS export aliases, case behavior and inaccessible mount metadata may prevent automatic matching. Use explicit verified aliases, never assume equal IP/DNS or share names prove identity. Preserve original path spelling and do not lowercase all paths. If an OS mount points below the required source root, it cannot be used as a complete root mapping; allow explicit separate source configuration rather than guessing ancestors.

Candidate generation order: previously approved mapping; exact share identity and prefix; explicit trusted alias; manual directory selection. Optionally use a user-selected parent directory and bounded shallow matching of known relative paths; never recursively scan unrelated disks. Validate with up to three authorized, distinct, reasonably sized sample documents and their server-provided SHA-256/size (all sampled files must match; use fewer if the source has fewer suitable documents). If no sample is available, keep unverified and explain. Only matching filenames/size is insufficient. Multiple matches require user choice; identical mirrors may all pass verification. Newly discovered roots require explicit initial approval, after which an unambiguous drive-letter remap for the same approved share can be proposed and reverified, with user confirmation before switching root. Discovery failure must not interrupt normal web/API features. Verification is evidence of matching files, not proof of complete share equivalence.

### 11.6 Safe resolution and native opening

1. Fetch a fresh authenticated locator for the exact document revision/location; verify server identity and current application access. Do not accept arbitrary paths from UI, document text or URL parameters as native IPC input.
2. Find an approved verified source mapping. Resolve using OS-native path APIs and validated relative segments. Reject empty/dot/dot-dot components, embedded slash/backslash, NUL, absolute/drive/UNC/device prefixes, Windows alternate streams, reserved device names and invalid/trailing-dot/space segments where applicable. Reject ambiguous case collisions and unrepresentable names rather than silently translating.
3. Join beneath the approved root, resolve filesystem identity/canonical paths and enforce component-aware containment. Reject symlink/junction/reparse-point escapes, unexpected nested mount escapes and non-regular files. Fail closed if the OS or filesystem cannot establish containment. Apply timeouts to network operations; account for UNC and long-path handling without bypassing validation.
4. Check expected byte size and stream SHA-256 of the target before open/reveal/copy. Compare stat/identity before and after verification; refuse stale, missing or changed revision. Hashing cost and latency to be benchmarked; report progress/cancel for large or remote files. Never silently substitute an older/current revision. Sample verification does not replace target verification.
5. Invoke OS-native default application or reveal action from trusted Rust code only, e.g. Tauri opener's Rust API with platform fallback. Allow only supported regular document formats; block executables, shortcuts, scripts and arbitrary URL/command targets. Do not pass untrusted values to shell interpreters. Native opening is an explicit handoff to the user's local OS and existing filesystem permissions.
6. Report actionable errors (`mapping_missing`, `mapping_unavailable`, `mapping_mismatch`, `path_unsafe`, `revision_changed`, `access_denied`, `native_open_failed`). Offer remap or server viewer/download; distinguish inaccessible share from document missing. Desktop does not change server source status based on local access failures.

Path verification reduces but cannot eliminate a race between final verification and an external native app reopening a path. Do not promise immutable bytes after handoff; warn for mutable/untrusted shares. A later explicit verified-copy opening mode can mitigate this limitation at cost of creating local copies. The desktop bridge never writes originals, but a native editor or file explorer may permit changes according to OS permissions; AssistDMS cannot enforce read-only access after handoff. Share permissions remain a separate security boundary: application revocation cannot revoke filesystem access already granted by the OS.

### 11.7 Platform interface and permissions

Shared frontend interface (illustrative):

```ts
interface PlatformCapabilities {
  nativeOpen: boolean;
  revealOriginal: boolean;
  discoverRoots: boolean;
  copyLocalPath: boolean;
  installablePwa: boolean;
}
interface NativeDocumentRef {
  documentId: string;
  revisionId: string;
  locationId: string;
}
interface PlatformAdapter {
  capabilities(): PlatformCapabilities;
  openOriginal(ref: NativeDocumentRef): Promise<void>;
  revealOriginal(ref: NativeDocumentRef): Promise<void>;
  copyLocalPath(ref: NativeDocumentRef): Promise<void>;
  discoverMappings(): Promise<MappingCandidate[]>;
}
```

Native Rust re-fetches locators and authorizes actions independently of frontend claims. Provide typed commands for listing candidates, directory selection, approving/removing mappings, and diagnostics; avoid generic `open_path`, `read_file`, `run_shell` or unrestricted HTTP IPC. Web/PWA implement unsupported native methods explicitly and do not fake functionality. Tauri capabilities scoped to bundled main window, minimum IPC commands; no unrestricted opener/filesystem/shell plugin permissions exposed to JS, remote content or document previews. Restrict CSP, prevent privileged navigation to remote content, and disable development tools in production as appropriate (not a security boundary). Sanitize displayed document text and links. Local configuration, tokens and cached paths protected by OS user permissions; no service worker in desktop shell. Local logs redact document names, share paths, tokens and credentials by default. On server/account switch, logout or revocation, clear active sessions and sensitive state; never reuse mappings under a different account/server. Provide explicit forget mappings/device controls.

## 12. API contract

REST JSON under `/api/v1`; OpenAPI generated from Rust contracts. Cursor pagination, request IDs, consistent problem-details errors, optimistic version checks (`If-Match` or equivalent) for edits, UTC timestamps and ISO dates. Authz applied to every route, including streamed results, thumbnails and downloads. Cookie-authenticated mutating endpoints validate CSRF; desktop bearer-only endpoints reject cookie fallback and use a separate token audience. No GET mutations.

| Method | Endpoint | Description |
|---|---|---|
| POST/DELETE | `/session` | Browser/PWA login/logout |
| GET | `/instance` | Stable non-secret instance UUID and supported API version; no source metadata |
| POST/DELETE | `/desktop/session` | Native login/revoke; scoped opaque bearer session with expiry; no token in URL |
| GET | `/sources/{id}/access-hints` | Authorized optional portable share descriptors; no local device mapping |
| GET | `/sources/{id}/mapping-samples` | Bounded authorized sample locators for verifying approved candidates |
| GET | `/me` | Current user and library memberships |
| GET/POST | `/libraries` | List/create libraries (admin policy) |
| GET/POST | `/sources` | List/register configured roots |
| GET/PATCH/DELETE | `/sources/{id}` | Update/disable/unregister source (never remove original) |
| POST | `/sources/{id}/scan` | Trigger scan; return job ID |
| GET/POST | `/inboxes` | List/configure managed inboxes (admin for configuration) |
| GET/PATCH | `/inboxes/{id}` | Status, policy, pause/resume |
| POST | `/inboxes/{id}/uploads` | Bounded authenticated upload; return intake item ID |
| GET | `/inboxes/{id}/items` | Scoped intake queue and filtering |
| GET | `/inbox-items/{id}` | Intake status, evidence and current proposal |
| POST | `/inbox-items/{id}/proposals` | Regenerate a filing proposal |
| GET/PATCH | `/filing-proposals/{id}` | View/edit target within allowlist; optimistic version |
| POST | `/filing-proposals/{id}/decision` | Approve, reject or defer exact version and target |
| GET/POST | `/filing-rules` | List/create rules (admin for mutation) |
| GET/PATCH | `/filing-rules/{id}` | Inspect or version a rule |
| POST | `/filing-rules/{id}/dry-run` | Preview matching items and targets without writes |
| GET | `/filing-destinations/{id}/folders` | Bounded authorized relative directory listing |
| GET | `/filing-operations` | Scoped operation history |
| GET | `/filing-operations/{id}` | Journal status and recovery warnings |
| POST | `/filing-operations/{id}/retry` | Request safe reconciliation/retry |
| POST | `/filing-operations/{id}/undo` | Request new authorized reverse operation |
| GET | `/documents` | Filtered list |
| GET/PATCH | `/documents/{id}` | Read/edit metadata |
| POST | `/documents/{id}/exclude` | Exclude from index |
| POST | `/documents/{id}/reprocess` | Re-run selected stages |
| GET | `/documents/{id}/revisions` | Revision history |
| GET | `/documents/{id}/revisions/{revision}/locations` | Authorized portable locators for available original copies |
| GET | `/documents/{id}/revisions/{revision}/original` | Authorized original download/stream |
| GET | `/documents/{id}/revisions/{revision}/pages/{page}` | Page text and geometry |
| GET | `/documents/{id}/revisions/{revision}/pages/{page}/preview` | Safe page preview |
| POST | `/search` | Keyword/semantic/hybrid retrieval |
| POST | `/ask` | Streaming answer and evidence events (fetch SSE) |
| GET/POST | `/entities` | List/create entities |
| GET/PATCH | `/entities/{id}` | Entity details/edit |
| POST | `/entities/{id}/merge` | Transactional merge with audit |
| POST | `/entities/{id}/split` | Reassign selected mentions |
| GET | `/templates` | Browse discovered templates |
| POST | `/templates/{id}/merge` | Merge templates |
| POST | `/templates/{id}/split` | Split memberships |
| GET | `/review` | Pending review items |
| POST | `/review/{id}/decision` | Accept/reject/correct |
| GET | `/jobs` | Scoped job status |
| POST | `/jobs/{id}/retry` | Retry failed job |
| POST | `/jobs/{id}/cancel` | Request cancellation |
| GET | `/events` | Scoped SSE progress events |
| GET | `/health/live`, `/health/ready` | Minimal liveness/readiness |

Filing mutations require appropriate editor/admin role, library membership, optimistic version and idempotency key for approval/retry/undo. The executor reauthorizes independently. For automatic approvals use a scoped service actor and immutable rule version. Return 409 on stale proposal or collision, 422 on invalid target, 403 on unauthorized destination; return 202 and operation ID for queued execution. SSE includes scoped intake/proposal/filing progress events; do not equate approval with completed relocation. Example approval body: `{"decision":"approve","proposal_version":3}` with a previously persisted exact target; edits use PATCH and create a new version. No API accepts arbitrary filesystem roots or a shell command.

Example search request:

```json
{
  "query": "proof of address",
  "mode": "hybrid",
  "filters": {"library_ids": ["<uuid>"], "document_types": ["invoice"], "date_from": "2025-01-01"},
  "limit": 20,
  "cursor": null
}
```

Each result includes document ID/title, revision, matching page/snippet, score/rank, authorized metadata and availability. API resolves scope independently; client-provided library IDs only narrow it. SSE answer event types: `started`, `delta`, `citation`, `tool_result`, `warning`, `completed`, `error`; include opaque answer/request IDs and no unauthorized metadata. User cancellation propagates where supported. Final citation validation/answer status is explicit; streamed text is provisional until completion.

Portable location response example (fictional IDs and hash):

```json
{
  "location_id": "location-uuid",
  "source_id": "source-uuid",
  "revision_id": "revision-uuid",
  "relative_segments": ["Invoices", "2025", "heating.pdf"],
  "sha256": "<64 lowercase hex characters>",
  "size_bytes": 182340,
  "availability": "available",
  "native_path_representable": true
}
```

Only expose locators to users authorized to access the original, including source/library policy. The server does not accept device-local root paths or learn how a client mounted a share. No endpoint triggers OS file opening; only the desktop client performs this locally. Use no-store for private responses, including sample locators and share hints. Browser and desktop clients have the same authorization checks and API contracts for content.

## 13. Security and privacy

### 13.1 Access model

Local authentication, no default shared credentials. First-run admin setup via explicit CLI/bootstrap secret. Passwords Argon2id, random salts; opaque high-entropy session token stored hashed, Secure/HttpOnly/SameSite cookies with expiry/revocation, CSRF tokens for state-changing calls, rate-limited login. TLS for LAN access; localhost HTTP only for explicit development. Optional local OIDC later. Desktop sessions use opaque high-entropy bearer tokens held by the Rust client, hashed at rest on server, explicit expiry/revocation and the same library authorization as cookies. The API must never accept tokens in query strings; native IPC cannot return token material to Vue. TLS trust is required, including LAN CA setup. Device logout revokes its session where reachable, removes vault token and clears state; if offline, erase local token immediately and document server-side expiry/admin revocation behavior.

Library roles: owner/admin, editor, viewer. Instance admin manages infrastructure but application access to content still requires membership; host/root operators inherently have access to disk/database. Default private libraries plus explicit shared household library. In V1 security boundary is library-level, not ad hoc document-level grants; move/copy to a shared library only as an explicit audited operation, never implicit entity sharing. Enforce library scope in SQL and application; PostgreSQL RLS as defense in depth using non-owner, non-BYPASSRLS request role and transaction-local identity. Use dedicated scoped worker/admin roles; ensure connection-pool reuse cannot retain another user's context. Only authorized editors can approve individual filing operations; library admins configure inboxes, destination scopes and auto rules, with instance operators provisioning physical mounts. Workers do not inherit general write authority. Apply access constraints to inboxes, proposals, destinations, operation history, original downloads, previews, vector/FTS searches, entities, jobs, derived counts, chat history and logs exposed through UI. Test cross-library isolation and revocation.

### 13.2 Network isolation

- No telemetry, analytics, remote font/CDN, external URL fetch or cloud inference path in runtime. Fail closed if local model unavailable.
- Pre-pull images, model artifacts and language packs in an explicit setup phase. Runtime egress blocked by host firewall/container networking, including DNS and IPv6 paths; permitted LAN inference endpoint only if explicitly configured. Ollama local-only/no-cloud configuration is additional defense, not substitute for network enforcement.
- Only web endpoint exposed to LAN; database and inference ports internal. No internet port-forwarding; optional local VPN for remote access.
- Desktop uses only the configured approved LAN/VPN server and explicitly approved file shares; do not send share discovery, local paths or document content to external services. OS-level SMB/NFS traffic is subject to user-managed network and credential policy. PWA and desktop must not rely on public update or telemetry services.
- Verify with packet capture/firewall logs during ingest, OCR, search, model failure and UI rendering. Document how to apply and test rules for the supported Linux host; a Compose network alone is not a complete egress guarantee.

### 13.3 Untrusted files and prompts

PDFs and OCR text may be malicious. Run parsing/rendering in isolated low-privilege process/container without network, capabilities, source-tree write access or arbitrary host paths. Use per-job scratch directory, resource/time/page/pixel limits, safe argument arrays (no shell), magic checking and cleanup. Do not mount Docker socket. Constrain original file access to configured roots with symlink/race-safe path resolution (e.g. openat2 beneath/no-symlink on supported Linux); verify current revision before serving. Do not follow PDF actions, remote links, scripts or embedded attachments automatically. Serve originals as downloads or safe PDF.js rendering with scripting/external navigation disabled; sanitize all text/markdown; apply CSP and nosniff. No secrets or document bodies in logs. Treat prompt injection as untrusted content; tools are allowlisted, read-only and independently authorized, with no arbitrary commands/SQL/network or filing/approval tools. The filing service is an isolated, policy-gated command path, never callable by model output directly. Validate untrusted metadata before using it in a filename.

### 13.4 Storage and deletion

Encrypt host volumes and backups using operator-managed mechanisms (e.g. LUKS); application-level field encryption is not a V1 promise because indexed text/vectors must remain searchable. Treat embeddings, OCR, cache and model prompts as sensitive as originals. Configurable retention for caches, missing revisions and chat history; chat persistence off by default. Purge derived data, embeddings, evidence and cache coherently; document backup retention limitations. Audit security-sensitive operations without recording sensitive content. No automatic deletion of archive originals or duplicate inbox files. Removing the verified intake entry as the final phase of an authorized relocation is permitted only after verified destination publication (§5.8).

## 14. Deployment and operations

Compose services: `web` (Rust API serving built Vue assets or local reverse proxy), `scanner`, `worker` (same Rust image with different command), `postgres` (pgvector-enabled), `ollama` (local GPU), and isolated extractor subprocess/service if needed. GPU gateway can be hosted in the worker or a dedicated Rust process, but all inference must pass through the same scheduler. Source mounts are read-only for API/scanner/processing workers; a separate `filer` service receives only explicitly approved inbox and destination mounts as writable, with no network egress except necessary internal DB/API and configured LAN storage. Optional upload intake uses restricted staging. Separate bounded scratch, durable filing staging and persistent cache volumes. Postgres and model volumes persistent. Database not published. Run as non-root, drop capabilities, read-only container root where possible, health checks, secrets via mounted files. Use pinned images and reproducible builds; migrations run as dedicated DB role before readiness.

Illustrative settings (implementation contract, not runnable Compose):

```toml
[server]
listen = "0.0.0.0:8080"
public_url = "https://assistdms.home.arpa"

[database]
url_file = "/run/secrets/database_url"

[scanner]
interval_seconds = 600
missing_grace_seconds = 86400

[[mounts]]
name = "household"
path = "/sources/household"
mode = "archive"

[[mounts]]
name = "intake"
path = "/sources/intake"
mode = "inbox"

# Illustrative policy; source/library UUIDs configured at runtime.
[filing]
default_mode = "review_only"
settle_seconds = 30
collision_policy = "review"
allow_cross_library = false
# Only the filer service gets writable bind mounts for explicitly allowed roots.

[ocr]
languages = ["eng", "deu"]
dpi = 300
cpu_workers = 2
max_pages = 500
max_file_mib = 250

[ai]
endpoint = "http://ollama:11434"
chat_model = "qwen3:8b"
classification_model = "qwen3:4b"
embedding_model = "qwen3-embedding:0.6b"
context_tokens = 4096
gpu_concurrency = 1
cloud_enabled = false

[privacy]
chat_history_enabled = false
```

Language defaults and limits are adjustable; models illustrative. GPU profiles for NVIDIA Container Toolkit; CPU-only supported with slower inference. Set resource quotas for PostgreSQL, OCR workers and model runner. Provide startup preflight for source mounts, DB extension/migrations, language packs, model dimensions and reachability. If AI offline, keyword search and manual CRUD continue. Do not expose secrets in config diagnostics.

### 14.1 Backups and recovery

Back up PostgreSQL using consistent dumps or physical backups, including schema, user edits, entity decisions, source configuration and model profile metadata. Back up secrets and deployment config securely; original files (including pending inbox items and filed destinations) are backed up independently. Coordinate filesystem snapshots with the operation journal where possible; pause filing during inconsistent backup/restore windows and reconcile before re-enabling auto mode. Generated caches can be rebuilt, but their backup is optional to speed recovery. Document restore into fresh installation: restore DB, remount sources, restore model versions, reconcile and rebuild missing artifacts. Support metadata export in JSON/CSV with stable IDs and evidence references. Test restore and migration rollback strategy; migration failures stop startup rather than partially serving an incompatible DB. Manual corrections cannot be reconstructed solely from originals.

### 14.2 Client distribution

The server ships the web/PWA build and local install assets; desktop installers are separate platform artifacts, not Docker services. Document trusted LAN HTTPS for browsers and desktop, installation, account/device revocation, and client mount examples. Desktop upgrades must preserve mapping schema via versioned local migrations or prompt for repair, and reject unsupported server API versions with a clear message. No requirement for desktop clients to host a GPU or connect to PostgreSQL. Packaging/signing and native OS dependencies are platform-specific; include build and offline installation instructions.

## 15. Proposed repository structure

```text
assistdms/
  Cargo.toml                 # workspace
  crates/
    domain/                  # types, policies, entity matching
    application/             # use cases and port traits
    persistence/             # SQLx repositories and job queue
    ingestion/               # scanner, OCR and pipeline stages, inbox intake
    filing/                  # deterministic proposals, rules, journal and safe executor
    inference/               # local providers and scheduler
    retrieval/               # FTS, vectors, RAG and analytical tools
    api/                     # Axum, auth, REST, SSE, OpenAPI
    cli/                     # serve, scan, worker, migrate, admin commands
  frontend/                  # shared Vue app, web/PWA and desktop build targets
    src/{components,views,stores,router,api}/
    src/platform/{web,pwa,desktop}/
    public/                  # local icons / PWA manifest assets
    tests/
  desktop/
    src-tauri/               # Tauri shell, capabilities, bundle config
      src/{ipc,transport,mapping,discovery,opening}/
    tests/                   # platform fixtures and native integration tests
  migrations/
  deploy/
    compose.yaml
    Dockerfile
    config.example.toml
  tests/
    fixtures/                # synthetic/anonymized PDFs and scans only
    integration/
    evaluation/              # labeled extraction/search/entity test sets
  docs/
    adr/
    threat-model.md
    operations.md
  .env.example
  README.md
  SPEC.md
  LICENSE
```

Keep pure domain logic independent of Axum, SQLx and OCR engines. Start with fewer crates if it improves delivery; module boundaries and adapter traits matter more than crate count. Use Cargo.lock, reproducible frontend lockfile, formatting/lint checks and dependency audit in CI. CI must not contain personal documents or require cloud models.

## 16. Testing and acceptance criteria

Reference benchmark corpus (proposed): 10,000 documents / up to 100,000 pages, plus labeled quality set of 100–200 diverse synthetic or anonymized documents; larger corpora are stretch goals. Record exact hardware, language, corpus composition, model digests and query concurrency. These are targets, not measured results.

| ID | Acceptance criterion |
|---|---|
| AC-01 | Ingest digital PDF, scan-only PDF, mixed PDF, JPEG, PNG and multipage TIFF; expected page text searchable with correct page links. |
| AC-02 | Rescanning unchanged data does not create extra revisions/jobs; duplicates preserve locations; rename retains identity; modified bytes create revision. |
| AC-03 | Failed NAS scan or missing mount never marks entire collection deleted; missing originals show explicit status. |
| AC-04 | Malformed/password-protected/oversize document fails safely, with visible status; other jobs continue. |
| AC-05 | Kill worker mid-job and restart; lease recovery produces exactly one published result per generation and no lost user edits. |
| AC-06 | Exact invoice identifier finds expected document in top results, including punctuation variants; semantic test questions retrieve relevant evidence without exact wording. |
| AC-07 | Initial quality targets on labeled holdout: keyword exact-ID recall@5 >= 95%, semantic/hybrid recall@10 >= 80%; report by language/document type and tune. |
| AC-08 | Classification macro-F1 >= 0.80 on agreed taxonomy; extracted numeric/date fields evaluated separately against ground truth; missing data stays null. |
| AC-09 | Auto-linked entities achieve >= 98% precision on labeled pairs before enabling automatic merges/links; no false merge in critical patient identity fixtures; report recall and review burden. |
| AC-10 | Template fixtures group repeated layouts and do not force identity matches for shared logos or generic forms; user can split mistaken clusters. |
| AC-11 | Every factual test answer has valid page citations; unsupported/missing evidence is flagged; analytical fixture totals match deterministic expected values, grouped by currency. |
| AC-12 | User A cannot retrieve user B's content via any API, vector search, preview, autocomplete, entity links, job event or chat history; test revocation and pooling. |
| AC-13 | Malicious document instructions cannot cause network calls, SQL execution, file writes or unauthorized retrieval; parser resource limits enforced. |
| AC-14 | Full workflow works with WAN blocked after provisioning; packet capture confirms no document-related external egress and no remote UI assets. |
| AC-15 | On reference SSD host, aim for warm p95 keyword < 300 ms and vector/hybrid DB retrieval < 1 s (excluding query embedding); measure end-to-end separately. |
| AC-16 | On 8 GB GPU, representative 4K-context prompts and extraction complete without OOM at concurrency 1; CPU fallback/local smaller model validated. Report time-to-first-token and throughput rather than promise fixed speed. |
| AC-17 | Manual corrections survive reprocessing, model change and backup/restore; new embeddings can be activated without breaking keyword search. |
| AC-18 | Original file hashes remain unchanged across ingest, reprocess, exclusion, purge and managed relocation; no unauthorized writes or archive moves; only the scoped executor can relocate approved intake files. |
| AC-19 | Same Vue feature flows work in browser, installed PWA and desktop; no desktop-native action is advertised as supported by web/PWA. |
| AC-20 | PWA installs on supported trusted HTTPS LAN origin, launches standalone, works online without WAN, shows disconnected shell offline; cache inspection finds no document/API/private metadata or token storage. |
| AC-21 | Windows discovers `Z:` mapped to a share root and `H:` mapped to a source subfolder, and handles explicit UNC mapping; all resolve the same authorized revision with no duplicated prefix. Native open/reveal/copy work in the interactive user session. |
| AC-22 | macOS and Linux discover representative SMB/NFS mounted roots; manual mapping works for local folders and unsupported providers. No full-disk or network scanning. |
| AC-23 | Multiple matching mirrors require selection; drive-letter changes, disconnect/reconnect, stale mapping and wrong-file hash produce correct states and safe fallback. Discovery never sends local paths to the server. |
| AC-24 | Native resolver rejects traversal, absolute/UNC/device path injection, alternate streams, reserved names, junction/symlink escapes, case ambiguity, unrepresentable names, stale revisions and unsupported file types. Test actual OS filesystems as well as pure functions. |
| AC-25 | Untrusted WebView content cannot invoke unrestricted filesystem/shell/HTTP commands; tokens inaccessible to JS storage; server switch/logout/revocation blocks subsequent native actions and clears sensitive state. |
| AC-26 | Native opening always requires user interaction and freshly authorized locator; mapping/hash failures never open another file. Offline API or unsupported filesystem falls back safely; original hashes unchanged by AssistDMS itself. |
| AC-27 | Desktop installers run on supported OS matrix, API version mismatch is explicit, local TLS works without WAN, and upgrade preserves device-local mapping configuration. |
| AC-28 | Completed drops/uploads enter inbox once; partial downloads, growing files and changed revisions never auto-file; rejected items stay available without repeated proposals. |
| AC-29 | Labeled invoice and prescription fixtures generate portable filenames and correct configured destination candidates; missing/conflicting facts and untrusted model paths require review. |
| AC-30 | Review-only never moves before approval; exact approval binds target/revision/policy; edits, stale versions, permission revocation and paused inbox block execution. |
| AC-31 | Explicit enabled rule auto-files trusted fixtures; unknown identities, collisions, sensitive default categories and ambiguous rules require manual review; corrections alone never enable automatic movement. |
| AC-32 | Same-filesystem and cross-filesystem filing preserve SHA-256, document/revision IDs and indexed artifacts, update portable locators and never overwrite external concurrent targets. |
| AC-33 | Inject crashes at every journal phase, simulate disk full, mount loss, source changes, concurrent jobs and unsupported NAS rename semantics; recovery never loses the only verified copy or blindly removes a source. |
| AC-34 | Exact and nonexact collisions, malicious names, symlink escapes, overlapping roots and cross-library targets fail safely; parser/AI/API cannot use executor to write arbitrary paths. |
| AC-35 | Undo succeeds only for unchanged eligible file with free original target, does not overwrite or auto-refile, and leaves a complete audit trail. |
| AC-36 | Inbox review, upload, history, bulk approval and rule dry-run work across web/PWA/desktop; stale native locator fails and refreshed destination opens only the verified revision. |
| AC-37 | Restore DB and independent filesystem backup with interrupted filing; automatic filing remains disabled until reconciliation; pending originals are not lost. |

Test layers: Rust unit/property tests (normalization, dates, money, roles, scoring, path safety, state machine); integration against real PostgreSQL+pgvector; OCR golden files; fake-model adapters for deterministic unit/CI tests; local-model evaluation suite; Vitest/Vue Test Utils and Playwright E2E; network isolation, malformed PDFs and authorization regression tests. Add shared frontend platform contract tests, PWA service worker/cache tests, Rust path/mapping property tests, native IPC authorization tests, and real Windows SMB (mapped drives/UNC), macOS/Linux mount and file-explorer smoke tests; mocks alone are insufficient for mount behavior. Golden fixtures must be synthetic/anonymized. Evaluate RAG groundedness and citation support manually as well as mechanically; a valid citation ID alone does not prove a claim.

## 17. Delivery milestones

| Phase | Deliverable / exit criteria |
|---|---|
| M0 — Skeleton | Rust workspace, Vue app with web/PWA platform adapters, Compose, migrations, local auth/library scope, CI |
| M1 — Catalog | Source registration, scans, hashing, revisions, durable jobs and source outage behavior, inbox discovery and upload staging (AC-02/03/05/18/28) |
| M2 — Read/search | PDF/image OCR, viewer, metadata CRUD, FTS and failure handling; installable PWA (AC-01/04/06/19/20) |
| M3 — Semantic | Local embedding adapter, pgvector, hybrid retrieval, model versioning (AC-07/15/17) |
| M4 — Intelligence | Schema-based classification, typed facts, structured invoice/prescription extraction, entity mentions and review (AC-08/09/17) |
| M5 — Review-only filing | Filing proposals from rules, metadata and extracted facts, manual approval, safe executor, journal/undo; no automatic filing (AC-29/30/32–36 for web/PWA) — MVP release after security and filing gates |
| M6 — Assistant | Local cited RAG, bounded analytical tools, streaming, 8 GB GPU tests (AC-11/16) |
| M7 — Desktop | Tauri shell, portable locators, Windows native opening/manual mapping and discovery, then macOS/Linux discovery and packages (AC-21–27) |
| M8 — Discovery | Automatic identity resolution refinements, visual templates, merge/split, entity browsing (AC-09/10) |
| M9 — Hardening | Backup/restore, rule-based auto-filing after AC-33 passes on the reference NAS, offline installation docs, admin workflows, full regression/quality suite (all ACs, including AC-31/37) — V1 release |

Security, access isolation, parser safety and offline behavior (AC-12/13/14/18 and applicable AC-20/24/25/26) are release gates for every externally usable milestone, not deferred to M9. Managed filing AC-28–37 are release gates for the relevant feature (including restore/reconciliation tests before automatic filing is enabled). Implement vertical slices before adding advanced ML features. No calendar estimates until hardware and sample corpus are known.

## 18. Open decisions and technical spikes

| Decision | Current proposal / validation needed |
|---|---|
| Public project name | AssistDMS selected. Formal trademark, package namespace and domain clearance remain pending before publication. |
| License | AGPL-3.0-only proposed to keep hosted modifications open; review dependency/model compatibility and alternatives. |
| GPU and RAM | NVIDIA 8 GB assumed for reference; actual GPU, host RAM, CPU and archive size/languages unknown. |
| PDF/OCR stack | Benchmark Poppler + Tesseract on representative mixed PDFs, tables, scans and languages; test native binary licenses/security. |
| Model selection | Measure candidate models on local hardware and language-specific documents; pin digests and validate dimensions. |
| Entity auto-link policy | Conservative review-first until labeled precision target is met; logo matches never independently authorize a merge. |
| Historical originals | Default no retained historical bytes; optional managed snapshot/archive mode later, explicit storage/retention decision. |
| User access model | Library-level scopes proposed; document-level sharing later if necessary. |
| Visual embeddings | CPU hashes/layout first; compare local image encoder accuracy/cost before mandatory deployment. |
| Source deletion policy | Mark missing, then optional explicit purge; finalize retention defaults with user. |
| Desktop scope | V1 only: Windows first, then macOS/Linux; validate actual OS/WebView support, signing/notarization, secure credential storage and package formats. |
| PWA offline | Shell-only cache proposed; no offline sensitive documents unless a future explicit encrypted offline storage design is approved. |
| Native mapping | Test real SMB mapped drives, UNC, DFS/aliases, NFS subtrees, long paths, symlinks, junctions, mount failures and multiple matches; discovery is best effort. |
| Native handoff | Benchmark per-open SHA-256 on NAS; path check cannot fully eliminate race after handoff or enforce external app read-only. |
| Desktop transport | Spike Tauri authenticated API transport, PDF.js range/chunk handling, bounded SSE relay, OS vault and local TLS trust. |
| Inbox defaults | Review-only, sensitive categories manual, dedicated server-accessible drop roots; confirm desired default naming templates and approval rules. |
| Filesystem safety | Validate no-clobber rename, flush/durability, source ownership/handoff, conditional cleanup and recovery on actual local/NAS filesystems; disable auto moves on unsupported roots. |
| Filing quality | Evaluate candidate destination accuracy and automatic routing precision on representative household folders; establish thresholds and test shadow mode before enabling auto. |
| Deployment isolation | Test concrete firewall/Compose setup and parser sandbox on supported Linux distribution; no claim of completed security audit. |

## 19. Reference implementations and documentation

These references support technology selection; AssistDMS is not based on another DMS. Exact dependency versions and deployment instructions are to be validated during implementation.

- Axum: https://github.com/tokio-rs/axum
- SQLx: https://github.com/launchbadge/sqlx
- PostgreSQL: https://www.postgresql.org/docs/current/
- pgvector (hybrid retrieval, filtered ANN): https://github.com/pgvector/pgvector
- pgvector Rust / SQLx adapter: https://github.com/pgvector/pgvector-rust
- Vue: https://vuejs.org/
- PDF.js: https://mozilla.github.io/pdf.js/
- Tauri 2 native opener: https://v2.tauri.app/plugin/opener/
- Tauri capabilities: https://v2.tauri.app/security/capabilities/
- Windows WNet APIs: https://learn.microsoft.com/en-us/windows/win32/wnet/wnet-functions
- Windows per-logon mapped drives: https://learn.microsoft.com/en-us/windows/desktop/services/services-and-redirected-drives
- PWA caching: https://developer.mozilla.org/en-US/docs/Web/Progressive_web_apps/Guides/Caching
- Linux mount information: https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html
- Tesseract: https://tesseract-ocr.github.io/
- Poppler: https://poppler.freedesktop.org/
- Ollama: https://docs.ollama.com/

---

This is a design specification, not implemented or benchmarked software. Proposed library choices, security controls, thresholds and performance targets are subject to the implementation spikes and acceptance tests above.
