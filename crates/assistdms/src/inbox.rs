//! Inbox review, filing rules, approvals and operation history over HTTP (SPEC.md §5.5–5.10,
//! §12). Approving writes an operation journal entry and queues it for the filer; nothing here
//! touches the filesystem except read-only collision checks.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    ApiError, AppState, analyze, audit,
    auth::CurrentUser,
    filing::{self, Rendered},
    libraries::require_role,
    sources::{EDIT, LibraryFilter, READ},
};

fn conflict(msg: &'static str) -> ApiError {
    ApiError(StatusCode::CONFLICT, msg)
}

fn invalid(msg: &'static str) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, msg)
}

/// Maps unique violations (an active operation for the item or target) to 409.
fn unique_conflict(e: sqlx::Error, msg: &'static str) -> ApiError {
    match &e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23505") => conflict(msg),
        _ => e.into(),
    }
}

/// Library and kind of a source the caller has one of `roles` in; 404 otherwise.
async fn source_of(
    db: &mut PgConnection,
    user: &CurrentUser,
    id: Uuid,
    roles: &[&str],
) -> Result<(Uuid, String), ApiError> {
    let row: (Uuid, String) = sqlx::query_as("SELECT library_id, kind FROM sources WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "source not found"))?;
    require_role(&mut *db, user, row.0, roles).await?;
    Ok(row)
}

/// Inbox items with their newest proposal and latest operation.
pub async fn items(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let mut conn = st.db.acquire().await?;
    let (_, kind) = source_of(&mut conn, &user, id, READ).await?;
    if kind != "inbox" {
        return Err(ApiError(StatusCode::NOT_FOUND, "not an inbox"));
    }
    // ponytail: newest 200 only; add cursor pagination when inboxes hold more.
    let items: Value = sqlx::query_scalar(
        "SELECT coalesce(jsonb_agg(x ORDER BY x.created_at DESC, x.id), '[]') FROM ( \
           SELECT i.id, r.document_id, d.title, i.state, r.mime, r.size_bytes, l.rel_path, \
             l.state = 'available' AS available, i.created_at, r.extraction_status, \
             (SELECT jsonb_build_object('id', p.id, 'version', p.version, 'origin', p.origin, \
                'status', p.status, 'dest_source_id', p.dest_source_id, 'dest_name', s.name, \
                'path', array_to_string(p.segments, '/'), 'blockers', p.blockers, 'notes', p.notes) \
              FROM filing_proposals p LEFT JOIN sources s ON s.id = p.dest_source_id \
              WHERE p.inbox_item_id = i.id ORDER BY p.version DESC LIMIT 1) AS proposal, \
             (SELECT jsonb_build_object('id', o.id, 'kind', o.kind, 'phase', o.phase, 'error', o.error) \
              FROM filing_operations o WHERE o.inbox_item_id = i.id \
              ORDER BY o.created_at DESC LIMIT 1) AS operation \
           FROM inbox_items i JOIN file_locations l ON l.id = i.location_id \
           JOIN document_revisions r ON r.id = i.revision_id \
           JOIN documents d ON d.id = r.document_id \
           WHERE l.source_id = $1 ORDER BY i.created_at DESC, i.id LIMIT 200) x",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Json(items))
}

#[derive(Deserialize)]
pub struct InboxPatch {
    filing_paused: bool,
}

/// Pauses or resumes filing for an inbox (library admins).
pub async fn update_inbox(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(patch): Json<InboxPatch>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    let (library, kind) = source_of(&mut tx, &user, id, &["admin"]).await?;
    if kind != "inbox" {
        return Err(conflict("only inboxes can be paused"));
    }
    sqlx::query("UPDATE sources SET filing_paused = $2 WHERE id = $1")
        .bind(id)
        .bind(patch.filing_paused)
        .execute(&mut *tx)
        .await?;
    let action = if patch.filing_paused {
        "inbox.pause"
    } else {
        "inbox.resume"
    };
    audit(
        &mut *tx,
        Some(user.id),
        action,
        Some(library),
        Some(id),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Library of an inbox item the caller has one of `roles` in.
async fn item_library(
    db: &mut PgConnection,
    user: &CurrentUser,
    id: Uuid,
    roles: &[&str],
) -> Result<Uuid, ApiError> {
    let library: Uuid = sqlx::query_scalar("SELECT library_id FROM inbox_items WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "inbox item not found"))?;
    require_role(&mut *db, user, library, roles).await?;
    Ok(library)
}

/// Builds a fresh proposal now; also reconsiders rejected or failed items.
pub async fn regenerate(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    item_library(&mut *st.db.acquire().await?, &user, id, EDIT).await?;
    let proposal = filing::propose(&st.db, &st.cfg, id, Some(user.id), true).await?;
    let proposal = proposal.ok_or(conflict("this item is being filed or already filed"))?;
    Ok(Json(json!({ "proposal_id": proposal })))
}

#[derive(FromRow)]
struct ProposalRow {
    id: Uuid,
    library_id: Uuid,
    inbox_item_id: Uuid,
    revision_id: Uuid,
    version: i32,
    origin: String,
    status: String,
    rule_id: Option<Uuid>,
    rule_version: Option<i32>,
    dest_source_id: Option<Uuid>,
    segments: Option<Vec<String>>,
    blockers: Vec<String>,
    notes: Vec<String>,
    item_state: String,
    item_revision: Uuid,
    latest: i32,
    paused: bool,
}

/// Loads a proposal and locks its inbox item, so decisions on one item are serialized.
async fn lock_proposal(
    tx: &mut PgConnection,
    user: &CurrentUser,
    id: Uuid,
) -> Result<ProposalRow, ApiError> {
    let p: ProposalRow = sqlx::query_as(
        "SELECT p.id, p.library_id, p.inbox_item_id, p.revision_id, p.version, p.origin, p.status, \
           p.rule_id, p.rule_version, p.dest_source_id, p.segments, p.blockers, p.notes, \
           i.state AS item_state, i.revision_id AS item_revision, \
           (SELECT max(version) FROM filing_proposals WHERE inbox_item_id = i.id) AS latest, \
           s.filing_paused AS paused \
         FROM filing_proposals p JOIN inbox_items i ON i.id = p.inbox_item_id \
         JOIN file_locations l ON l.id = i.location_id JOIN sources s ON s.id = l.source_id \
         WHERE p.id = $1 FOR UPDATE OF i",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "proposal not found"))?;
    require_role(&mut *tx, user, p.library_id, EDIT).await?;
    Ok(p)
}

#[derive(Deserialize)]
pub struct ProposalEdit {
    /// The version being edited; a newer one makes this request stale.
    version: i32,
    dest_source_id: Uuid,
    /// Relative path below the destination, file name last; sanitized server-side.
    path: String,
}

/// A reviewer's own destination; stored as a new proposal version to approve.
pub async fn edit_proposal(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(edit): Json<ProposalEdit>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut tx = st.db.begin().await?;
    let p = lock_proposal(&mut tx, &user, id).await?;
    if p.version != edit.version || p.version != p.latest || p.status != "proposed" {
        return Err(conflict("this proposal is out of date; reload the inbox"));
    }
    let rendered = filing::render_user(
        &mut tx,
        &st.cfg,
        p.inbox_item_id,
        edit.dest_source_id,
        &edit.path,
    )
    .await?
    .map_err(|e| {
        tracing::debug!(e, "rejected destination");
        invalid("the destination path is not usable; use folder names separated by /")
    })?;
    let new_id = filing::insert_proposal(
        &mut tx,
        p.inbox_item_id,
        p.revision_id,
        "user",
        &rendered,
        Some(user.id),
    )
    .await?;
    tx.commit().await?;
    let body = json!({
        "id": new_id,
        "path": rendered.segments.map(|s| s.join("/")),
        "blockers": rendered.blockers,
    });
    Ok((StatusCode::CREATED, Json(body)))
}

#[derive(Deserialize)]
pub struct DecisionBody {
    decision: String,
    version: i32,
}

/// Approves (queues the move) or rejects one exact proposal version.
pub async fn decide(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<DecisionBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut tx = st.db.begin().await?;
    let p = lock_proposal(&mut tx, &user, id).await?;
    if p.version != body.version || p.version != p.latest || p.status != "proposed" {
        return Err(conflict("this proposal is out of date; reload the inbox"));
    }
    match body.decision.as_str() {
        "reject" => {
            sqlx::query(
                "UPDATE filing_proposals SET status = 'rejected', decided_by = $2, \
                   decided_at = now() WHERE id = $1",
            )
            .bind(p.id)
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
            filing::set_item_state(&mut tx, p.inbox_item_id, "rejected").await?;
            audit(
                &mut *tx,
                Some(user.id),
                "filing.reject",
                Some(p.library_id),
                Some(p.inbox_item_id),
                json!({ "proposal_id": p.id }),
            )
            .await?;
            tx.commit().await?;
            return Ok((StatusCode::OK, Json(json!({ "state": "rejected" }))));
        }
        "approve" => {}
        _ => return Err(invalid("decision must be approve or reject")),
    }
    if p.item_state != "awaiting_review" || p.revision_id != p.item_revision {
        return Err(conflict("the inbox item changed; reload the inbox"));
    }
    if p.paused {
        return Err(conflict("filing is paused for this inbox"));
    }
    if !p.blockers.is_empty() {
        return Err(conflict("resolve the listed problems before approving"));
    }
    // The approval binds what the reviewer saw: re-render under current data and refuse if
    // anything differs (new facts, edited metadata, rule changes, a new collision).
    let fresh = filing::recheck(
        &mut tx,
        &st.cfg,
        p.inbox_item_id,
        &p.origin,
        p.dest_source_id,
        p.segments.clone(),
    )
    .await?;
    let seen = Rendered {
        rule_id: p.rule_id,
        rule_version: p.rule_version,
        dest_source_id: p.dest_source_id,
        segments: p.segments.clone(),
        blockers: p.blockers.clone(),
        notes: p.notes.clone(),
    };
    let changed = if p.origin == "rule" {
        fresh != seen
    } else {
        !fresh.blockers.is_empty()
    };
    if changed {
        if p.origin == "rule" {
            filing::insert_proposal(
                &mut tx,
                p.inbox_item_id,
                p.revision_id,
                "rule",
                &fresh,
                None,
            )
            .await?;
            tx.commit().await?;
        }
        return Err(conflict("the proposal changed; review the new version"));
    }
    let (Some(dest), Some(segments)) = (p.dest_source_id, p.segments) else {
        return Err(conflict("this proposal has no destination"));
    };
    let operation: Uuid = sqlx::query_scalar(
        "INSERT INTO filing_operations (library_id, kind, inbox_item_id, proposal_id, revision_id, \
           sha256, size_bytes, from_source_id, from_path, to_source_id, to_path, approved_by) \
         SELECT i.library_id, 'file', i.id, $2, r.id, r.sha256, r.size_bytes, l.source_id, \
           l.rel_path, $3, $4, $5 \
         FROM inbox_items i JOIN file_locations l ON l.id = i.location_id \
         JOIN document_revisions r ON r.id = i.revision_id WHERE i.id = $1 \
         RETURNING id",
    )
    .bind(p.inbox_item_id)
    .bind(p.id)
    .bind(dest)
    .bind(segments.join("/"))
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| unique_conflict(e, "another filing is in progress for this item or target"))?;
    sqlx::query(
        "UPDATE filing_proposals SET status = 'approved', decided_by = $2, decided_at = now() \
         WHERE id = $1",
    )
    .bind(p.id)
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    filing::set_item_state(&mut tx, p.inbox_item_id, "approved").await?;
    filing::enqueue(&mut tx, operation).await?;
    let details = json!({ "operation_id": operation, "proposal_id": p.id, "to_source_id": dest });
    audit(
        &mut *tx,
        Some(user.id),
        "filing.approve",
        Some(p.library_id),
        Some(p.inbox_item_id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "operation_id": operation })),
    ))
}

/// Filing history, newest first.
pub async fn operations(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<LibraryFilter>,
) -> Result<Json<Value>, ApiError> {
    // ponytail: newest 200 only; add paging with history filters.
    let ops: Value = sqlx::query_scalar(
        "SELECT coalesce(jsonb_agg(x ORDER BY x.created_at DESC, x.id), '[]') FROM ( \
           SELECT o.id, o.library_id, o.kind, o.phase, o.error, o.inbox_item_id, o.reverses, \
             o.created_at, o.finished_at, d.id AS document_id, d.title, u.username AS approved_by, \
             fs.name AS from_name, o.from_path, ts.name AS to_name, o.to_path, \
             (o.kind = 'file' AND o.phase = 'completed' AND NOT EXISTS (SELECT 1 FROM \
               filing_operations u2 WHERE u2.reverses = o.id AND u2.phase <> 'failed')) AS can_undo \
           FROM filing_operations o \
           JOIN library_members m ON m.library_id = o.library_id AND m.user_id = $1 \
           JOIN document_revisions r ON r.id = o.revision_id JOIN documents d ON d.id = r.document_id \
           JOIN users u ON u.id = o.approved_by \
           JOIN sources fs ON fs.id = o.from_source_id JOIN sources ts ON ts.id = o.to_source_id \
           WHERE $2::uuid IS NULL OR o.library_id = $2 \
           ORDER BY o.created_at DESC, o.id LIMIT 200) x",
    )
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(ops))
}

#[derive(FromRow)]
struct OpRow {
    library_id: Uuid,
    kind: String,
    phase: String,
    inbox_item_id: Uuid,
    to_source_id: Uuid,
    to_path: String,
    revision_id: Uuid,
}

async fn lock_operation(
    tx: &mut PgConnection,
    user: &CurrentUser,
    id: Uuid,
) -> Result<OpRow, ApiError> {
    let op: OpRow = sqlx::query_as(
        "SELECT library_id, kind, phase, inbox_item_id, to_source_id, to_path, revision_id \
         FROM filing_operations WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "operation not found"))?;
    require_role(&mut *tx, user, op.library_id, EDIT).await?;
    Ok(op)
}

/// Queues the reverse move of a completed filing, if the filed file is still as filed.
pub async fn undo(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let mut tx = st.db.begin().await?;
    let op = lock_operation(&mut tx, &user, id).await?;
    if op.kind != "file" || op.phase != "completed" {
        return Err(conflict("only completed filings can be undone"));
    }
    let eligible: bool = sqlx::query_scalar(
        "SELECT i.state = 'filed' AND NOT s.filing_paused \
           AND NOT EXISTS (SELECT 1 FROM filing_operations u WHERE u.reverses = $1 AND u.phase <> 'failed') \
           AND EXISTS (SELECT 1 FROM file_locations l WHERE l.source_id = $2 AND l.rel_path = $3 \
             AND l.state = 'available' AND l.revision_id = $4) \
         FROM inbox_items i JOIN file_locations il ON il.id = i.location_id \
         JOIN sources s ON s.id = il.source_id WHERE i.id = $5",
    )
    .bind(id)
    .bind(op.to_source_id)
    .bind(&op.to_path)
    .bind(op.revision_id)
    .bind(op.inbox_item_id)
    .fetch_one(&mut *tx)
    .await?;
    if !eligible {
        return Err(conflict(
            "this filing cannot be undone: it was undone already, the inbox is paused, or the filed file moved",
        ));
    }
    let undo: Uuid = sqlx::query_scalar(
        "INSERT INTO filing_operations (library_id, kind, inbox_item_id, reverses, revision_id, \
           sha256, size_bytes, from_source_id, from_path, to_source_id, to_path, approved_by) \
         SELECT library_id, 'undo', inbox_item_id, id, revision_id, sha256, size_bytes, \
           to_source_id, to_path, from_source_id, from_path, $2 \
         FROM filing_operations WHERE id = $1 RETURNING id",
    )
    .bind(id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| unique_conflict(e, "another operation is in progress for this item or path"))?;
    filing::enqueue(&mut tx, undo).await?;
    audit(
        &mut *tx,
        Some(user.id),
        "filing.undo",
        Some(op.library_id),
        Some(undo),
        json!({ "reverses": id }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "operation_id": undo }))))
}

/// Retries removing the inbox original after a completed copy.
pub async fn retry(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    let op = lock_operation(&mut tx, &user, id).await?;
    if op.phase != "source_cleanup_pending" {
        return Err(conflict("only an unfinished cleanup can be retried"));
    }
    filing::enqueue(&mut tx, id).await?;
    audit(
        &mut *tx,
        Some(user.id),
        "filing.retry",
        Some(op.library_id),
        Some(id),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::ACCEPTED)
}

// ---------------------------------------------------------------------------------------------
// Rules

pub async fn rules(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<LibraryFilter>,
) -> Result<Json<Value>, ApiError> {
    let rules: Value = sqlx::query_scalar(
        "SELECT coalesce(jsonb_agg(x ORDER BY x.library_id, x.position, x.created_at, x.id), '[]') \
         FROM (SELECT r.id, r.library_id, r.name, r.position, r.doc_type, r.dest_source_id, \
           s.name AS dest_name, r.template, r.enabled, r.version, r.created_at, r.updated_at \
         FROM filing_rules r JOIN sources s ON s.id = r.dest_source_id \
         JOIN library_members m ON m.library_id = r.library_id AND m.user_id = $1 \
         WHERE $2::uuid IS NULL OR r.library_id = $2) x",
    )
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(rules))
}

#[derive(Deserialize)]
pub struct RuleBody {
    library_id: Option<Uuid>,
    name: String,
    #[serde(default)]
    position: i32,
    doc_type: Option<String>,
    dest_source_id: Uuid,
    template: String,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

/// Validates a rule for `library`: name, type, an archive destination in the same library
/// and a parseable template.
async fn check_rule(tx: &mut PgConnection, library: Uuid, r: &RuleBody) -> Result<(), ApiError> {
    if !(1..=200).contains(&r.name.trim().chars().count()) {
        return Err(invalid("a rule needs a name of at most 200 characters"));
    }
    if r.doc_type
        .as_deref()
        .is_some_and(|t| !analyze::TYPES.contains(&t))
    {
        return Err(invalid("unknown document type"));
    }
    let dest: Option<(Uuid, String)> =
        sqlx::query_as("SELECT library_id, kind FROM sources WHERE id = $1")
            .bind(r.dest_source_id)
            .fetch_optional(&mut *tx)
            .await?;
    if dest != Some((library, "archive".into())) {
        return Err(invalid(
            "the destination must be an archive source of the same library",
        ));
    }
    if let Err(e) = filing::validate_template(&r.template) {
        tracing::debug!(e, "rejected template");
        return Err(invalid(
            "invalid template: use folders separated by / and placeholders such as {year}, {document_type}, {issuer}",
        ));
    }
    Ok(())
}

pub async fn create_rule(
    State(st): State<AppState>,
    user: CurrentUser,
    Json(r): Json<RuleBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let library = r.library_id.ok_or(invalid("library_id is required"))?;
    let mut tx = st.db.begin().await?;
    require_role(&mut *tx, &user, library, &["admin"]).await?;
    check_rule(&mut tx, library, &r).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO filing_rules (library_id, name, position, doc_type, dest_source_id, template, \
           enabled) VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(library)
    .bind(r.name.trim())
    .bind(r.position)
    .bind(&r.doc_type)
    .bind(r.dest_source_id)
    .bind(r.template.trim())
    .bind(r.enabled)
    .fetch_one(&mut *tx)
    .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "filing_rule.create",
        Some(library),
        Some(id),
        json!({ "template": r.template }),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

async fn rule_library(
    tx: &mut PgConnection,
    user: &CurrentUser,
    id: Uuid,
) -> Result<Uuid, ApiError> {
    let library: Uuid = sqlx::query_scalar("SELECT library_id FROM filing_rules WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "rule not found"))?;
    require_role(&mut *tx, user, library, &["admin"]).await?;
    Ok(library)
}

/// Replaces a rule's settings and bumps its version, which makes approvals under the old
/// version stale.
pub async fn update_rule(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(r): Json<RuleBody>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    let library = rule_library(&mut tx, &user, id).await?;
    check_rule(&mut tx, library, &r).await?;
    sqlx::query(
        "UPDATE filing_rules SET name = $2, position = $3, doc_type = $4, dest_source_id = $5, \
           template = $6, enabled = $7, version = version + 1, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(r.name.trim())
    .bind(r.position)
    .bind(&r.doc_type)
    .bind(r.dest_source_id)
    .bind(r.template.trim())
    .bind(r.enabled)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "filing_rule.update",
        Some(library),
        Some(id),
        json!({ "template": r.template, "enabled": r.enabled }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_rule(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    let library = rule_library(&mut tx, &user, id).await?;
    sqlx::query("DELETE FROM filing_rules WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "filing_rule.delete",
        Some(library),
        Some(id),
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Shows where this rule would file each item awaiting review, without storing anything.
pub async fn dry_run(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let mut tx = st.db.begin().await?;
    let library = rule_library(&mut tx, &user, id).await?;
    let items: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT i.id, d.title FROM inbox_items i JOIN document_revisions r ON r.id = i.revision_id \
         JOIN documents d ON d.id = r.document_id \
         WHERE i.library_id = $1 AND i.state IN ('discovered', 'awaiting_review', 'failed') \
         ORDER BY i.created_at DESC LIMIT 100",
    )
    .bind(library)
    .fetch_all(&mut *tx)
    .await?;
    let mut preview = Vec::new();
    for (item, title) in items {
        let r = filing::render_with(&mut tx, &st.cfg, item, Some(id)).await?;
        if r.rule_id.is_none() {
            continue; // the rule does not match this item's type
        }
        preview.push(json!({
            "inbox_item_id": item,
            "title": title,
            "path": r.segments.map(|s| s.join("/")),
            "blockers": r.blockers,
            "notes": r.notes,
        }));
    }
    tx.rollback().await?;
    Ok(Json(Value::Array(preview)))
}
