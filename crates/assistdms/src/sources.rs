//! Sources, scans, inbox uploads and the document catalog over HTTP (SPEC.md §4, §5.5, §12).

use std::path::Path as FsPath;

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{
    ApiError, AppState, audit,
    auth::CurrentUser,
    jobs,
    libraries::require_role,
    scan::{self, FileStat, Hashed, Source},
};

pub const EDIT: &[&str] = &["admin", "editor"];
pub const READ: &[&str] = &["admin", "editor", "viewer"];

/// Mount aliases an admin can register sources under; host paths stay private.
pub async fn mounts(State(st): State<AppState>, _user: CurrentUser) -> Json<Vec<String>> {
    Json(st.cfg.mounts.keys().cloned().collect())
}

#[derive(Deserialize)]
pub struct FolderQuery {
    library_id: Uuid,
    /// `mount/folder/...`; empty lists the mounts.
    #[serde(default)]
    path: String,
}

/// Lists sub-folders for the source picker (library admins). Only folders inside configured
/// mounts are shown: no files, links or hidden entries, and never a host path.
pub async fn folders(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(q): Query<FolderQuery>,
) -> Result<Json<Value>, ApiError> {
    require_role(&st.db, &user, q.library_id, &["admin"]).await?;
    let full = q.path.trim_matches('/');
    if full.is_empty() {
        let mounts: Vec<&String> = st.cfg.mounts.keys().collect();
        return Ok(Json(
            json!({ "path": "", "folders": mounts, "truncated": false }),
        ));
    }
    let not_found = || ApiError(StatusCode::NOT_FOUND, "folder not found");
    let (mount, path) = split_mount_path(&st.cfg, full).ok_or_else(not_found)?;
    let root = scan::source_root(&st.cfg, mount, path).map_err(|_| not_found())?;
    let mut names = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.starts_with('.') && entry.file_type()?.is_dir() {
                names.push(name);
            }
        }
        Ok(names)
    })
    .await??;
    names.sort_by_key(|n| n.to_lowercase());
    // ponytail: first 500 folders only; add a filter box if a mount has more at one level.
    let truncated = names.len() > 500;
    names.truncate(500);
    Ok(Json(
        json!({ "path": full, "folders": names, "truncated": truncated }),
    ))
}

#[derive(Deserialize)]
pub struct LibraryFilter {
    pub library_id: Option<Uuid>,
}

#[derive(Serialize, FromRow)]
pub struct SourceRow {
    id: Uuid,
    library_id: Uuid,
    name: String,
    kind: String,
    mount: String,
    path: String,
    scan_interval_seconds: i32,
    enabled: bool,
    filing_paused: bool,
    available: i64,
    missing: i64,
    last_scan_status: Option<String>,
    last_scan_started_at: Option<DateTime<Utc>>,
    last_scan_finished_at: Option<DateTime<Utc>>,
    last_scan_error: Option<String>,
    last_scan_stats: Option<Value>,
}

pub async fn list(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<LibraryFilter>,
) -> Result<Json<Vec<SourceRow>>, ApiError> {
    let rows = sqlx::query_as(
        "SELECT s.id, s.library_id, s.name, s.kind, s.mount, s.path, s.scan_interval_seconds, \
           s.enabled, s.filing_paused, \
           (SELECT count(*) FROM file_locations l WHERE l.source_id = s.id AND l.state = 'available') AS available, \
           (SELECT count(*) FROM file_locations l WHERE l.source_id = s.id AND l.state = 'missing') AS missing, \
           r.status AS last_scan_status, r.started_at AS last_scan_started_at, \
           r.finished_at AS last_scan_finished_at, r.error AS last_scan_error, r.stats AS last_scan_stats \
         FROM sources s \
         JOIN library_members m ON m.library_id = s.library_id AND m.user_id = $1 \
         LEFT JOIN LATERAL (SELECT * FROM scan_runs WHERE source_id = s.id \
           ORDER BY started_at DESC LIMIT 1) r ON true \
         WHERE $2::uuid IS NULL OR s.library_id = $2 \
         ORDER BY s.name, s.id",
    )
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows))
}

#[derive(Deserialize)]
pub struct NewSource {
    library_id: Uuid,
    /// Defaults to the folder's name.
    #[serde(default)]
    name: String,
    kind: String,
    /// `mount/folder/...`: a configured mount name, then folders inside it. (Older clients
    /// send the mount separately; it is then prefixed.)
    #[serde(default)]
    path: String,
    mount: Option<String>,
}

/// Splits `mount/folder/...` into a configured mount and a valid relative path.
fn split_mount_path<'a>(cfg: &crate::Config, full: &'a str) -> Option<(&'a str, &'a str)> {
    let full = full.trim_matches('/');
    let (mount, path) = full.split_once('/').unwrap_or((full, ""));
    (cfg.mounts.contains_key(mount) && scan::valid_relative_path(path)).then_some((mount, path))
}

pub async fn create(
    State(st): State<AppState>,
    user: CurrentUser,
    Json(new): Json<NewSource>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_role(&st.db, &user, new.library_id, &["admin"]).await?;
    let full = match &new.mount {
        Some(m) => format!("{m}/{}", new.path.trim_matches('/')),
        None => new.path.clone(),
    };
    let invalid = |m| ApiError(StatusCode::UNPROCESSABLE_ENTITY, m);
    let (mount, path) = split_mount_path(&st.cfg, &full).ok_or(invalid(
        "choose a folder inside one of the configured mounts",
    ))?;
    if scan::source_root(&st.cfg, mount, path).is_err() {
        return Err(invalid("that folder does not exist or is not readable"));
    }
    let name = match new.name.trim() {
        "" => path
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .unwrap_or(mount),
        n => n,
    };
    if name.chars().count() > 200 || !["archive", "inbox"].contains(&new.kind.as_str()) {
        return Err(invalid(
            "need a name of at most 200 characters and kind archive or inbox",
        ));
    }
    let mut tx = st.db.begin().await?;
    let overlaps: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sources WHERE library_id = $1 AND mount = $2 AND \
           (path = '' OR $3 = '' OR path = $3 OR starts_with($3, path || '/') OR starts_with(path, $3 || '/')))",
    )
    .bind(new.library_id)
    .bind(mount)
    .bind(path)
    .fetch_one(&mut *tx)
    .await?;
    if overlaps {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "overlaps a source already in this library",
        ));
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO sources (library_id, name, kind, mount, path) VALUES ($1, $2, $3, $4, $5) \
         RETURNING id",
    )
    .bind(new.library_id)
    .bind(name)
    .bind(&new.kind)
    .bind(mount)
    .bind(path)
    .fetch_one(&mut *tx)
    .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "source.create",
        Some(new.library_id),
        Some(id),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let job_id = enqueue_scan(&st.db, id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "scan_job_id": job_id })),
    ))
}

pub async fn scan(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let source = load_source(&st.db, &user, id, EDIT).await?;
    let job_id = enqueue_scan(&st.db, source.id).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "job_id": job_id }))))
}

/// Unregisters a source. Files on disk are never touched. Documents that were found only in
/// this source leave the library with their text, details and reviews; filing rules, proposals
/// and history that point into it go too.
pub async fn remove(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let source = load_source(&st.db, &user, id, &["admin"]).await?;
    let mut tx = st.db.begin().await?;
    // Approvals key-share this row, so none can start a move while we check and delete.
    sqlx::query("SELECT 1 FROM sources WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let moving: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filing_operations WHERE (from_source_id = $1 \
           OR to_source_id = $1) AND phase NOT IN ('completed', 'failed'))",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if moving {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "a filing move into or out of this source has not finished",
        ));
    }
    let documents: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.document_id FROM file_locations l \
         JOIN document_revisions r ON r.id = l.revision_id WHERE l.source_id = $1",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM sources WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    // ponytail: their page previews stay in the cache volume until it is cleared.
    let removed = sqlx::query(
        "DELETE FROM documents d WHERE d.id = ANY($1) AND NOT EXISTS (SELECT 1 \
           FROM document_revisions r JOIN file_locations l ON l.revision_id = r.id \
           WHERE r.document_id = d.id)",
    )
    .bind(&documents)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query(
        "UPDATE jobs SET state = 'cancelled', finished_at = now() \
         WHERE idempotency_key = 'scan:' || $1 AND state IN ('queued', 'retry_wait')",
    )
    .bind(id.to_string())
    .execute(&mut *tx)
    .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "source.delete",
        Some(source.library_id),
        Some(id),
        json!({ "documents_removed": removed }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "documents_removed": removed })))
}

async fn enqueue_scan(db: &PgPool, source_id: Uuid) -> sqlx::Result<Uuid> {
    let payload = json!({ "source_id": source_id });
    jobs::enqueue(db, "scan_source", &format!("scan:{source_id}"), payload).await
}

/// Loads a source the caller may act on; 404 for non-members.
async fn load_source(
    db: &PgPool,
    user: &CurrentUser,
    id: Uuid,
    roles: &[&str],
) -> Result<Source, ApiError> {
    let source: Source =
        sqlx::query_as("SELECT id, library_id, kind, mount, path FROM sources WHERE id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "source not found"))?;
    require_role(db, user, source.library_id, roles).await?;
    Ok(source)
}

#[derive(Deserialize)]
pub struct UploadQuery {
    name: Option<String>,
}

/// Streams an upload into the inbox folder. The client's file name is kept as the document
/// title only; the stored name is generated, and the file appears under it atomically.
pub async fn upload(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let source = load_source(&st.db, &user, id, EDIT).await?;
    if source.kind != "inbox" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "uploads go to inbox sources only",
        ));
    }
    let root = scan::source_root(&st.cfg, &source.mount, &source.path).map_err(|_| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "inbox folder is unavailable",
        )
    })?;
    let upload_id = Uuid::new_v4();
    let partial = root.join(format!(".upload-{upload_id}.part"));
    let written = write_upload(&partial, body, st.cfg.max_file_bytes).await;
    let (sha256, head) = match written {
        Ok(done) => done,
        Err(e) => {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(e);
        }
    };
    let Some((mime, ext)) = scan::sniff(&head) else {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "only PDF, JPEG, PNG and TIFF files are accepted",
        ));
    };
    let name = format!("upload-{upload_id}.{ext}");
    let target = root.join(&name);
    tokio::fs::rename(&partial, &target).await?;
    let stat = FileStat::of(&tokio::fs::symlink_metadata(&target).await?);
    let title = query
        .name
        .map(|n| n.trim().chars().take(200).collect::<String>())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| name.clone());

    let file = Hashed { sha256, mime, stat };
    let mut tx = st.db.begin().await?;
    let done = scan::catalog(&mut tx, &source, &name, &title, &file).await?;
    let details = json!({ "size_bytes": stat.size });
    audit(
        &mut *tx,
        Some(user.id),
        "inbox.upload",
        Some(source.library_id),
        done.inbox_item_id,
        details,
    )
    .await?;
    tx.commit().await?;
    let body = json!({ "item_id": done.inbox_item_id, "document_id": done.document_id });
    Ok((StatusCode::CREATED, Json(body)))
}

/// Writes the body to a new file, enforcing the size limit. Returns SHA-256 and first bytes.
async fn write_upload(
    path: &FsPath,
    mut body: Body,
    max: u64,
) -> Result<(Vec<u8>, Vec<u8>), ApiError> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let (mut hasher, mut size, mut head) = (Sha256::new(), 0u64, Vec::new());
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| ApiError(StatusCode::BAD_REQUEST, "upload interrupted"))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        size += data.len() as u64;
        if size > max {
            return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "file is too large"));
        }
        if head.len() < 8 {
            head.extend_from_slice(&data[..data.len().min(8 - head.len())]);
        }
        hasher.update(&data);
        file.write_all(&data).await?;
    }
    file.sync_all().await?;
    Ok((hasher.finalize().to_vec(), head))
}
