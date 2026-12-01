//! Documents over HTTP: list, detail, metadata edits, originals, page text and previews, and
//! keyword search (SPEC.md §9.1, §11.1, §12).

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    ApiError, AppState, audit,
    auth::CurrentUser,
    embeddings, extract, jobs,
    libraries::require_role,
    review::{FACT_COLUMNS, FactRow, MENTION_COLUMNS, MentionRow},
    scan::{self, FileStat},
    sources::{EDIT, LibraryFilter, READ},
};

/// Marks the start and end of a highlighted search term in snippets (Unicode private use).
const MARK_START: &str = "\u{E000}";
const MARK_END: &str = "\u{E001}";

#[derive(Serialize, FromRow)]
pub struct DocumentRow {
    id: Uuid,
    library_id: Uuid,
    title: String,
    document_date: Option<NaiveDate>,
    doc_type: Option<String>,
    tags: Vec<String>,
    mime: String,
    size_bytes: i64,
    page_count: Option<i32>,
    extraction_status: String,
    available: bool,
    created_at: DateTime<Utc>,
}

pub async fn list(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<LibraryFilter>,
) -> Result<Json<Vec<DocumentRow>>, ApiError> {
    // ponytail: newest 200 only; add cursor pagination when libraries outgrow one screen.
    let rows = sqlx::query_as(
        "SELECT d.id, d.library_id, d.title, d.document_date, d.doc_type, d.tags, r.mime, \
           r.size_bytes, r.page_count, r.extraction_status, \
           EXISTS (SELECT 1 FROM file_locations l WHERE l.revision_id = r.id AND l.state = 'available') AS available, \
           d.created_at \
         FROM documents d \
         JOIN library_members m ON m.library_id = d.library_id AND m.user_id = $1 \
         JOIN document_revisions r ON r.id = d.current_revision_id \
         WHERE $2::uuid IS NULL OR d.library_id = $2 \
         ORDER BY d.created_at DESC, d.id LIMIT 200",
    )
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Serialize, FromRow)]
struct Detail {
    id: Uuid,
    library_id: Uuid,
    title: String,
    document_date: Option<NaiveDate>,
    doc_type: Option<String>,
    tags: Vec<String>,
    notes: Option<String>,
    language: Option<String>,
    summary: Option<String>,
    /// Metadata fields set by a user; analysis leaves them alone.
    user_fields: Vec<String>,
    version: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    revision_id: Uuid,
    mime: String,
    size_bytes: i64,
    sha256: String,
    page_count: Option<i32>,
    extraction_status: String,
    extraction_failure: Option<String>,
    extraction_message: Option<String>,
    extracted_at: Option<DateTime<Utc>>,
    /// State of the latest extraction job, so the UI can show queued/retrying work.
    extraction_job: Option<String>,
    analysis_job: Option<String>,
}

#[derive(Serialize, FromRow)]
struct AnalysisRow {
    model: String,
    prompt_version: i32,
    status: String,
    pages_analyzed: i32,
    page_count: i32,
    error: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Serialize, FromRow)]
struct Location {
    source_name: String,
    source_kind: String,
    rel_path: String,
    state: String,
    last_seen_at: DateTime<Utc>,
}

/// Library of a document the caller may act on; 404 for non-members and unknown ids alike.
async fn authorize(
    db: &PgPool,
    user: &CurrentUser,
    id: Uuid,
    roles: &[&str],
) -> Result<Uuid, ApiError> {
    let library: Uuid = sqlx::query_scalar("SELECT library_id FROM documents WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "document not found"))?;
    require_role(db, user, library, roles).await?;
    Ok(library)
}

pub async fn detail(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    authorize(&st.db, &user, id, READ).await?;
    detail_response(&st.db, id).await
}

async fn detail_response(db: &PgPool, id: Uuid) -> Result<Response, ApiError> {
    let detail: Detail = sqlx::query_as(
        "SELECT d.id, d.library_id, d.title, d.document_date, d.doc_type, d.tags, d.notes, \
           d.language, d.summary, d.user_fields, d.version, d.created_at, d.updated_at, r.id AS revision_id, r.mime, r.size_bytes, \
           encode(r.sha256, 'hex') AS sha256, r.page_count, r.extraction_status, \
           r.extraction_failure, r.extraction_message, r.extracted_at, \
           (SELECT state FROM jobs WHERE idempotency_key = 'extract:' || r.id \
             ORDER BY created_at DESC LIMIT 1) AS extraction_job, \
           (SELECT state FROM jobs WHERE idempotency_key = 'analyze:' || r.id \
             ORDER BY created_at DESC LIMIT 1) AS analysis_job \
         FROM documents d JOIN document_revisions r ON r.id = d.current_revision_id \
         WHERE d.id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    let locations: Vec<Location> = sqlx::query_as(
        "SELECT s.name AS source_name, s.kind AS source_kind, l.rel_path, l.state, l.last_seen_at \
         FROM file_locations l JOIN sources s ON s.id = l.source_id \
         WHERE l.revision_id = $1 ORDER BY l.state, s.name, l.rel_path",
    )
    .bind(detail.revision_id)
    .fetch_all(db)
    .await?;
    let analysis: Option<AnalysisRow> = sqlx::query_as(
        "SELECT model, prompt_version, status, pages_analyzed, page_count, error, created_at \
         FROM analysis_runs WHERE revision_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(detail.revision_id)
    .fetch_optional(db)
    .await?;
    let facts: Vec<FactRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FACT_COLUMNS} FROM extracted_facts f WHERE f.document_id = $1 \
         ORDER BY f.field, f.review_status, f.created_at"
    )))
    .bind(id)
    .fetch_all(db)
    .await?;
    let mentions: Vec<MentionRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {MENTION_COLUMNS} FROM entity_mentions m \
         LEFT JOIN entities e ON e.id = m.entity_id WHERE m.document_id = $1 \
         ORDER BY m.review_status, m.role, m.name"
    )))
    .bind(id)
    .fetch_all(db)
    .await?;
    let etag = format!("\"{}\"", detail.version);
    let mut body = serde_json::to_value(&detail)?;
    body["available"] = locations.iter().any(|l| l.state == "available").into();
    body["locations"] = serde_json::to_value(&locations)?;
    body["analysis"] = serde_json::to_value(&analysis)?;
    body["facts"] = serde_json::to_value(&facts)?;
    body["mentions"] = serde_json::to_value(&mentions)?;
    Ok(([(header::ETAG, etag)], Json(body)).into_response())
}

/// Editable metadata. PATCH replaces all of these fields; send the current values for fields
/// that should not change.
#[derive(Deserialize)]
pub struct Metadata {
    title: String,
    document_date: Option<NaiveDate>,
    doc_type: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    notes: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    summary: Option<String>,
}

pub async fn update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(meta): Json<Metadata>,
) -> Result<Response, ApiError> {
    let library = authorize(&st.db, &user, id, EDIT).await?;
    let version: i32 = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim_start_matches("W/").trim_matches('"').parse().ok())
        .ok_or(ApiError(
            StatusCode::PRECONDITION_REQUIRED,
            "send If-Match with the document version",
        ))?;
    let invalid = |detail| ApiError(StatusCode::UNPROCESSABLE_ENTITY, detail);
    let title = meta.title.trim();
    if !(1..=200).contains(&title.chars().count()) {
        return Err(invalid("title must be 1 to 200 characters"));
    }
    let doc_type = meta
        .doc_type
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if doc_type.is_some_and(|t| t.chars().count() > 100) {
        return Err(invalid("type must be at most 100 characters"));
    }
    let mut tags: Vec<String> = meta
        .tags
        .iter()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    tags.sort();
    tags.dedup();
    if tags.len() > 50 || tags.iter().any(|t| t.chars().count() > 50) {
        return Err(invalid("at most 50 tags of up to 50 characters"));
    }
    let notes = meta
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let language = meta
        .language
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let summary = meta
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    if language.is_some_and(|l| l.chars().count() > 50)
        || summary.is_some_and(|s| s.chars().count() > 2000)
    {
        return Err(invalid(
            "language at most 50, summary at most 2000 characters",
        ));
    }
    if notes.is_some_and(|n| n.chars().count() > 10_000) {
        return Err(invalid("notes must be at most 10000 characters"));
    }

    let mut tx = st.db.begin().await?;
    let updated: Option<i32> = sqlx::query_scalar(
        "UPDATE documents SET title = $3, document_date = $4, doc_type = $5, tags = $6, \
           notes = $7, language = $8, summary = $9, version = version + 1, updated_at = now(), \
           user_fields = ARRAY(SELECT DISTINCT f FROM unnest(user_fields || ARRAY[ \
             CASE WHEN title IS DISTINCT FROM $3 THEN 'title' END, \
             CASE WHEN document_date IS DISTINCT FROM $4 THEN 'document_date' END, \
             CASE WHEN doc_type IS DISTINCT FROM $5 THEN 'doc_type' END, \
             CASE WHEN language IS DISTINCT FROM $8 THEN 'language' END, \
             CASE WHEN summary IS DISTINCT FROM $9 THEN 'summary' END]) f \
             WHERE f IS NOT NULL ORDER BY f) \
         WHERE id = $1 AND version = $2 RETURNING version",
    )
    .bind(id)
    .bind(version)
    .bind(title)
    .bind(meta.document_date)
    .bind(doc_type)
    .bind(&tags)
    .bind(notes)
    .bind(language)
    .bind(summary)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(new_version) = updated else {
        return Err(ApiError(
            StatusCode::PRECONDITION_FAILED,
            "the document was changed by someone else; reload and try again",
        ));
    };
    let details = json!({ "version": new_version });
    audit(
        &mut *tx,
        Some(user.id),
        "document.update",
        Some(library),
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    detail_response(&st.db, id).await
}

/// Queues text extraction of the current revision again.
pub async fn reprocess(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    authorize(&st.db, &user, id, EDIT).await?;
    let revision: Uuid =
        sqlx::query_scalar("SELECT current_revision_id FROM documents WHERE id = $1")
            .bind(id)
            .fetch_one(&st.db)
            .await?;
    let payload = json!({ "revision_id": revision });
    let key = format!("extract:{revision}");
    let job_id = jobs::enqueue(&st.db, "extract_revision", &key, payload).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))))
}

/// Mime type of a revision that belongs to the document.
async fn revision_mime(db: &PgPool, id: Uuid, revision: Uuid) -> Result<String, ApiError> {
    sqlx::query_scalar("SELECT mime FROM document_revisions WHERE id = $1 AND document_id = $2")
        .bind(revision)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "revision not found"))
}

#[derive(Deserialize)]
pub struct OriginalQuery {
    #[serde(default)]
    inline: bool,
}

#[derive(FromRow)]
struct OriginalLocation {
    mount: String,
    path: String,
    rel_path: String,
    size_bytes: i64,
    mtime_ns: i64,
    inode: i64,
}

/// Streams an original. PDFs always download; JPEG and PNG may be shown inline for the viewer.
/// Only a copy whose stat still matches the last scan is served.
pub async fn original(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((id, revision)): Path<(Uuid, Uuid)>,
    Query(query): Query<OriginalQuery>,
) -> Result<Response, ApiError> {
    authorize(&st.db, &user, id, READ).await?;
    let mime = revision_mime(&st.db, id, revision).await?;
    let title: String = sqlx::query_scalar("SELECT title FROM documents WHERE id = $1")
        .bind(id)
        .fetch_one(&st.db)
        .await?;
    let locations: Vec<OriginalLocation> = sqlx::query_as(
        "SELECT s.mount, s.path, l.rel_path, l.size_bytes, l.mtime_ns, l.inode \
         FROM file_locations l JOIN sources s ON s.id = l.source_id \
         WHERE l.revision_id = $1 AND l.state = 'available' AND s.enabled \
         ORDER BY l.last_seen_at DESC",
    )
    .bind(revision)
    .fetch_all(&st.db)
    .await?;
    let mut opened = None;
    for loc in locations {
        let cfg = st.cfg.clone();
        let result = tokio::task::spawn_blocking(move || {
            scan::open_original(&cfg, &loc.mount, &loc.path, &loc.rel_path).map(|(file, stat)| {
                let expected = FileStat {
                    size: loc.size_bytes,
                    mtime_ns: loc.mtime_ns,
                    inode: loc.inode,
                };
                (stat == expected).then_some(file)
            })
        })
        .await?;
        if let Ok(Some(file)) = result {
            opened = Some(file);
            break;
        }
    }
    let file = opened.ok_or(ApiError(
        StatusCode::NOT_FOUND,
        "no unchanged copy of the original is available",
    ))?;
    let inline = query.inline && matches!(mime.as_str(), "image/jpeg" | "image/png");
    let disposition = if inline {
        "inline".to_owned()
    } else {
        format!("attachment; filename=\"{}\"", download_name(&title, &mime))
    };
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(
        tokio::fs::File::from_std(file),
    ));
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_DISPOSITION, disposition),
            // Even if a browser renders it, the response gets no script or same-origin powers.
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_owned()),
        ],
        body,
    )
        .into_response())
}

/// ASCII-only file name for Content-Disposition, with an extension matching the content.
// ponytail: non-ASCII titles lose their accents; add RFC 6266 filename* if that matters.
fn download_name(title: &str, mime: &str) -> String {
    let ext = match mime {
        "application/pdf" => "pdf",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        _ => "tif",
    };
    let stem: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .-_()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = stem.trim();
    if stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    }
}

#[derive(Serialize, FromRow)]
pub struct PageText {
    page_no: i32,
    text: String,
    method: String,
    ocr_confidence: Option<f32>,
}

pub async fn page(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((id, revision, page)): Path<(Uuid, Uuid, i32)>,
) -> Result<Json<PageText>, ApiError> {
    authorize(&st.db, &user, id, READ).await?;
    revision_mime(&st.db, id, revision).await?;
    let page = sqlx::query_as(
        "SELECT page_no, text, method, ocr_confidence FROM pages \
         WHERE revision_id = $1 AND page_no = $2",
    )
    .bind(revision)
    .bind(page)
    .fetch_optional(&st.db)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "page not found"))?;
    Ok(Json(page))
}

/// JPEG preview rendered by the worker; images are shown from their original instead.
pub async fn preview(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((id, revision, page)): Path<(Uuid, Uuid, u32)>,
) -> Result<Response, ApiError> {
    authorize(&st.db, &user, id, READ).await?;
    revision_mime(&st.db, id, revision).await?;
    let path = extract::preview_path(&st.cfg, revision, page);
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "no preview for this page"))?;
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"))],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct SearchRequest {
    query: String,
    /// `hybrid` (default), `keyword` or `semantic`.
    mode: Option<String>,
    /// Narrows the search to these libraries; membership still applies.
    library_ids: Option<Vec<Uuid>>,
    limit: Option<i64>,
    cursor: Option<String>,
}

#[derive(Serialize, FromRow)]
struct Hit {
    document_id: Uuid,
    library_id: Uuid,
    title: String,
    revision_id: Uuid,
    mime: String,
    page: i32,
    /// The query matched an identifier exactly, ignoring punctuation and spacing.
    exact: bool,
    /// Relevance for ordering only: keyword rank, cosine similarity, or fused RRF score.
    rank: f32,
    /// Page text around the match. Keyword matches wrap terms in U+E000 ... U+E001.
    snippet: String,
    /// Which retrievers found the document: `keyword`, `semantic`.
    #[sqlx(skip)]
    matched: Vec<&'static str>,
}

/// Candidates per retriever before fusion.
const CANDIDATES: i64 = 50;
/// Reciprocal rank fusion constant (SPEC.md §9.1).
const RRF_K: f32 = 60.0;

/// Search over current, available revisions in the caller's libraries (SPEC.md §9.1).
///
/// Keyword: page text and titles; identifier-like queries (letters and digits, at least 4
/// characters with a digit) also match exactly, ignoring punctuation and spacing, and rank
/// first. Semantic: nearest passages by the active embedding model. Hybrid fuses both by
/// reciprocal rank, keeping exact identifier matches on top; without an active model it falls
/// back to keyword search with a warning.
// ponytail: the cursor is an offset; switch to keyset pagination if results shift under users.
pub async fn search(
    State(st): State<AppState>,
    user: CurrentUser,
    Json(req): Json<SearchRequest>,
) -> Result<Json<Value>, ApiError> {
    let query = req.query.trim();
    if query.is_empty() || query.chars().count() > 500 {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "query must be 1 to 500 characters",
        ));
    }
    let mode = req.mode.as_deref().unwrap_or("hybrid");
    if !["hybrid", "keyword", "semantic"].contains(&mode) {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "mode must be hybrid, keyword or semantic",
        ));
    }
    let limit = req.limit.unwrap_or(20).clamp(1, 100);
    let offset: i64 = match req.cursor.as_deref() {
        None => 0,
        Some(c) => c
            .parse()
            .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid cursor"))?,
    };
    let scope = (user.id, req.library_ids.as_deref());

    if mode == "keyword" {
        let mut hits = keyword(&st.db, scope, query, limit + 1, offset).await?;
        let next = (hits.len() as i64 > limit).then(|| (offset + limit).to_string());
        hits.truncate(limit as usize);
        return Ok(Json(
            json!({ "results": hits, "next_cursor": next, "mode": "keyword", "warnings": [] }),
        ));
    }

    let mut warnings = Vec::new();
    let semantic_hits = match embeddings::query_vector(&st.db, &st.cfg, query).await {
        Ok((model, vector)) => Some(semantic(&st.db, scope, model, vector).await?),
        Err(why) => {
            warnings.push(format!("Semantic search is unavailable: {why}."));
            None
        }
    };
    let used = match (mode, &semantic_hits) {
        ("hybrid", Some(_)) => "hybrid",
        ("hybrid", None) => "keyword",
        _ => "semantic",
    };
    let keyword_hits = if mode == "hybrid" {
        keyword(&st.db, scope, query, CANDIDATES, 0).await?
    } else {
        Vec::new()
    };
    let fused = fuse(keyword_hits, semantic_hits.unwrap_or_default());
    let next = (fused.len() as i64 > offset + limit).then(|| (offset + limit).to_string());
    let page: Vec<Hit> = fused
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    Ok(Json(
        json!({ "results": page, "next_cursor": next, "mode": used, "warnings": warnings }),
    ))
}

/// Combines ranked lists by reciprocal rank fusion, one entry per document. Exact identifier
/// matches stay first; keyword snippets (with highlights) win over passage text.
fn fuse(keyword: Vec<Hit>, semantic: Vec<Hit>) -> Vec<Hit> {
    let mut fused: Vec<Hit> = Vec::new();
    for (list, name) in [(keyword, "keyword"), (semantic, "semantic")] {
        for (rank, mut hit) in list.into_iter().enumerate() {
            let score = 1.0 / (RRF_K + rank as f32 + 1.0);
            match fused.iter_mut().find(|h| h.document_id == hit.document_id) {
                Some(existing) => {
                    existing.rank += score;
                    existing.matched.push(name);
                }
                None => {
                    hit.rank = score;
                    hit.matched = vec![name];
                    fused.push(hit);
                }
            }
        }
    }
    fused.sort_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then(b.rank.total_cmp(&a.rank))
            .then(a.document_id.cmp(&b.document_id))
    });
    fused
}

/// Caller and optional library narrowing.
type Scope<'a> = (Uuid, Option<&'a [Uuid]>);

async fn keyword(
    db: &PgPool,
    (user, libraries): Scope<'_>,
    query: &str,
    limit: i64,
    offset: i64,
) -> sqlx::Result<Vec<Hit>> {
    let compact: String = query
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_uppercase)
        .collect();
    let identifier = (compact.chars().count() >= 4 && compact.chars().any(|c| c.is_numeric()))
        .then(|| format!("%{compact}%"));
    let headline = format!(
        "MaxFragments=2, MaxWords=25, MinWords=10, StartSel={MARK_START}, StopSel={MARK_END}"
    );
    let mut hits: Vec<Hit> = sqlx::query_as(
        "WITH scope AS (SELECT library_id FROM library_members \
             WHERE user_id = $1 AND ($2::uuid[] IS NULL OR library_id = ANY($2))), \
           q AS (SELECT websearch_to_tsquery('english', $3) AS tsq), \
           hits AS ( \
             SELECT p.revision_id, p.page_no, true AS exact, 1::real AS rank FROM pages p \
             WHERE p.library_id IN (SELECT library_id FROM scope) AND p.compact LIKE $4 \
             UNION ALL \
             SELECT p.revision_id, p.page_no, false, ts_rank_cd(p.search_vector, q.tsq) \
             FROM pages p, q \
             WHERE p.library_id IN (SELECT library_id FROM scope) AND p.search_vector @@ q.tsq \
             UNION ALL \
             SELECT d.current_revision_id, 1, false, 0.5 FROM documents d, q \
             WHERE d.library_id IN (SELECT library_id FROM scope) \
               AND to_tsvector('english', d.title) @@ q.tsq), \
           best AS ( \
             SELECT DISTINCT ON (d.id) d.id AS document_id, d.library_id, d.title, \
               h.revision_id, h.page_no, h.exact, h.rank \
             FROM hits h JOIN documents d ON d.current_revision_id = h.revision_id \
             WHERE EXISTS (SELECT 1 FROM file_locations l \
               WHERE l.revision_id = h.revision_id AND l.state = 'available') \
             ORDER BY d.id, h.exact DESC, h.rank DESC, h.page_no) \
         SELECT b.document_id, b.library_id, b.title, b.revision_id, r.mime, b.page_no AS page, \
           b.exact, b.rank, ts_headline('english', coalesce(p.text, ''), q.tsq, $5) AS snippet \
         FROM best b CROSS JOIN q \
         JOIN document_revisions r ON r.id = b.revision_id \
         LEFT JOIN pages p ON p.revision_id = b.revision_id AND p.page_no = b.page_no \
         ORDER BY b.exact DESC, b.rank DESC, b.document_id \
         LIMIT $6 OFFSET $7",
    )
    .bind(user)
    .bind(libraries)
    .bind(query)
    .bind(identifier)
    .bind(headline)
    .bind(limit)
    .bind(offset)
    .fetch_all(db)
    .await?;
    for hit in &mut hits {
        hit.matched = vec!["keyword"];
    }
    Ok(hits)
}

/// Nearest passages by cosine distance, best passage per document.
async fn semantic(
    db: &PgPool,
    (user, libraries): Scope<'_>,
    model: Uuid,
    vector: pgvector::Vector,
) -> sqlx::Result<Vec<Hit>> {
    let rows: Vec<Hit> = sqlx::query_as(
        "WITH scope AS (SELECT library_id FROM library_members \
             WHERE user_id = $1 AND ($2::uuid[] IS NULL OR library_id = ANY($2))) \
         SELECT d.id AS document_id, d.library_id, d.title, c.revision_id, r.mime, \
           c.page_no AS page, false AS exact, (1 - (e.embedding <=> $4))::real AS rank, \
           left(c.text, 300) AS snippet \
         FROM chunk_embeddings e \
         JOIN chunks c ON c.id = e.chunk_id \
         JOIN documents d ON d.current_revision_id = c.revision_id \
         JOIN document_revisions r ON r.id = c.revision_id \
         WHERE e.model_id = $3 AND e.library_id IN (SELECT library_id FROM scope) \
           AND EXISTS (SELECT 1 FROM file_locations l \
             WHERE l.revision_id = c.revision_id AND l.state = 'available') \
         ORDER BY e.embedding <=> $4 LIMIT 200",
    )
    .bind(user)
    .bind(libraries)
    .bind(model)
    .bind(vector)
    .fetch_all(db)
    .await?;
    let mut best: Vec<Hit> = Vec::new();
    for mut hit in rows {
        if best.len() as i64 == CANDIDATES {
            break;
        }
        if !best.iter().any(|b| b.document_id == hit.document_id) {
            hit.matched = vec!["semantic"];
            best.push(hit);
        }
    }
    Ok(best)
}
