//! Review of model suggestions: typed facts and entity mentions (SPEC.md §5.3, §6.2).
//! Confirmed and user-entered values win over later analysis; rejections are remembered.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    ApiError, AppState,
    analyze::{self, FactValue},
    audit,
    auth::CurrentUser,
    libraries::require_role,
    sources::{EDIT, LibraryFilter, READ},
};

#[derive(Serialize, FromRow)]
pub struct FactRow {
    pub id: Uuid,
    pub document_id: Uuid,
    pub field: String,
    /// Text, ISO date or decimal string, whichever kind the field has.
    pub value: String,
    pub currency: Option<String>,
    pub page: Option<i32>,
    pub quote: Option<String>,
    pub evidence_found: bool,
    pub origin: String,
    pub review_status: String,
}

pub const FACT_COLUMNS: &str = "f.id, f.document_id, f.field, \
    coalesce(f.value_text, f.value_date::text, f.value_amount::text) AS value, f.currency, \
    f.page, f.quote, f.evidence_found, f.origin, f.review_status";

#[derive(Serialize, FromRow)]
pub struct MentionRow {
    pub id: Uuid,
    pub document_id: Uuid,
    pub name: String,
    pub kind: String,
    pub role: Option<String>,
    pub page: Option<i32>,
    pub quote: Option<String>,
    pub evidence_found: bool,
    pub entity_id: Option<Uuid>,
    pub entity_name: Option<String>,
    pub entity_status: Option<String>,
    pub match_reason: Option<String>,
    pub review_status: String,
}

pub const MENTION_COLUMNS: &str = "m.id, m.document_id, m.name, m.kind, m.role, m.page, m.quote, \
    m.evidence_found, m.entity_id, e.name AS entity_name, e.status AS entity_status, \
    m.match_reason, m.review_status";

/// Types and their fields, for forms.
pub async fn document_types(_user: CurrentUser) -> Json<Value> {
    let fields: serde_json::Map<String, Value> = analyze::FIELDS
        .iter()
        .map(|(t, f)| {
            let list: Vec<Value> = f
                .iter()
                .map(|(n, k)| json!({ "name": n, "kind": format!("{k:?}").to_lowercase() }))
                .collect();
            ((*t).to_owned(), Value::Array(list))
        })
        .collect();
    Json(json!({ "types": analyze::TYPES, "fields": fields, "roles": analyze::ROLES }))
}

#[derive(Deserialize)]
pub struct Decision {
    decision: String,
}

fn decided(d: &Decision) -> Result<&'static str, ApiError> {
    match d.decision.as_str() {
        "confirm" => Ok("confirmed"),
        "reject" => Ok("rejected"),
        _ => Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "decision must be confirm or reject",
        )),
    }
}

/// Library of a fact or mention row the caller may review; 404 otherwise.
async fn library_of(
    db: &PgPool,
    user: &CurrentUser,
    table: &'static str,
    id: Uuid,
) -> Result<Uuid, ApiError> {
    let sql = match table {
        "facts" => "SELECT library_id FROM extracted_facts WHERE id = $1",
        _ => "SELECT library_id FROM entity_mentions WHERE id = $1",
    };
    let library: Uuid = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "not found"))?;
    require_role(db, user, library, EDIT).await?;
    Ok(library)
}

pub async fn review_fact(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> Result<StatusCode, ApiError> {
    let status = decided(&d)?;
    let library = library_of(&st.db, &user, "facts", id).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "UPDATE extracted_facts SET review_status = $2, reviewed_by = $3, reviewed_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    let details = json!({ "decision": status });
    audit(
        &mut *tx,
        Some(user.id),
        "fact.review",
        Some(library),
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct NewFact {
    field: String,
    value: String,
    currency: Option<String>,
    page: Option<i32>,
    /// A suggested fact this value corrects; it is marked rejected.
    replaces: Option<Uuid>,
}

/// Enters or corrects a fact by hand. User values are confirmed and survive reanalysis.
pub async fn add_fact(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(document_id): Path<Uuid>,
    Json(new): Json<NewFact>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let library: Uuid = sqlx::query_scalar("SELECT library_id FROM documents WHERE id = $1")
        .bind(document_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "document not found"))?;
    require_role(&st.db, &user, library, EDIT).await?;
    let invalid = |m| ApiError(StatusCode::UNPROCESSABLE_ENTITY, m);
    let kind = analyze::any_field_kind(&new.field).ok_or(invalid("unknown field"))?;
    let value = analyze::parse_value(kind, &new.value, new.currency.as_deref()).ok_or(invalid(
        "invalid value: dates are YYYY-MM-DD, amounts like 1234.50 with a 3-letter currency code",
    ))?;
    let (text, date, amount, currency): (Option<String>, Option<NaiveDate>, Option<String>, _) =
        match value {
            FactValue::Text(t) => (Some(t), None, None, None),
            FactValue::Date(d) => (None, Some(d), None, None),
            FactValue::Money(m, c) => (None, None, Some(m), c),
        };
    let mut tx = st.db.begin().await?;
    if let Some(old) = new.replaces {
        sqlx::query(
            "UPDATE extracted_facts SET review_status = 'rejected', reviewed_by = $3, \
               reviewed_at = now() WHERE id = $1 AND document_id = $2",
        )
        .bind(old)
        .bind(document_id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    }
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO extracted_facts (library_id, document_id, field, value_text, value_date, \
           value_amount, currency, page, origin, review_status, reviewed_by, reviewed_at) \
         VALUES ($1, $2, $3, $4, $5, $6::numeric, $7, $8, 'user', 'confirmed', $9, now()) \
         RETURNING id",
    )
    .bind(library)
    .bind(document_id)
    .bind(&new.field)
    .bind(text)
    .bind(date)
    .bind(amount)
    .bind(currency)
    .bind(new.page)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    let details = json!({ "field": new.field });
    audit(
        &mut *tx,
        Some(user.id),
        "fact.add",
        Some(library),
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

/// Confirms a mention (and its entity) or rejects the link; a rejected link is never
/// suggested again for that name.
pub async fn review_mention(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> Result<StatusCode, ApiError> {
    let status = decided(&d)?;
    let library = library_of(&st.db, &user, "mentions", id).await?;
    let mut tx = st.db.begin().await?;
    let entity: Option<Uuid> = sqlx::query_scalar(
        "UPDATE entity_mentions SET review_status = $2, reviewed_by = $3, reviewed_at = now() \
         WHERE id = $1 RETURNING entity_id",
    )
    .bind(id)
    .bind(status)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if status == "confirmed" {
        sqlx::query("UPDATE entities SET status = 'confirmed' WHERE id = $1")
            .bind(entity)
            .execute(&mut *tx)
            .await?;
    }
    let details = json!({ "decision": status, "entity_id": entity });
    audit(
        &mut *tx,
        Some(user.id),
        "mention.review",
        Some(library),
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, FromRow)]
struct PendingFact {
    #[sqlx(flatten)]
    #[serde(flatten)]
    fact: FactRow,
    title: String,
    library_id: Uuid,
}

#[derive(Serialize, FromRow)]
struct PendingMention {
    #[sqlx(flatten)]
    #[serde(flatten)]
    mention: MentionRow,
    title: String,
    library_id: Uuid,
}

/// Suggestions waiting for review in the caller's libraries, newest first.
pub async fn pending(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<LibraryFilter>,
) -> Result<Json<Value>, ApiError> {
    // ponytail: newest 100 of each; add paging with bulk review.
    let facts: Vec<PendingFact> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FACT_COLUMNS}, d.title, d.library_id FROM extracted_facts f \
         JOIN documents d ON d.id = f.document_id \
         JOIN library_members lm ON lm.library_id = f.library_id AND lm.user_id = $1 \
         WHERE f.review_status = 'suggested' AND ($2::uuid IS NULL OR f.library_id = $2) \
         ORDER BY f.created_at DESC, f.id LIMIT 100"
    )))
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_all(&st.db)
    .await?;
    let mentions: Vec<PendingMention> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {MENTION_COLUMNS}, d.title, d.library_id FROM entity_mentions m \
         JOIN documents d ON d.id = m.document_id \
         JOIN library_members lm ON lm.library_id = m.library_id AND lm.user_id = $1 \
         LEFT JOIN entities e ON e.id = m.entity_id \
         WHERE m.review_status = 'suggested' AND ($2::uuid IS NULL OR m.library_id = $2) \
         ORDER BY m.created_at DESC, m.id LIMIT 100"
    )))
    .bind(user.id)
    .bind(filter.library_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!({ "facts": facts, "mentions": mentions })))
}

#[derive(Deserialize)]
pub struct EntityFilter {
    library_id: Option<Uuid>,
    q: Option<String>,
}

#[derive(Serialize, FromRow)]
pub struct EntityRow {
    id: Uuid,
    library_id: Uuid,
    kind: String,
    name: String,
    status: String,
    documents: i64,
    created_at: DateTime<Utc>,
}

/// Entities in the caller's libraries with how many documents mention them (not rejected).
pub async fn entities(
    State(st): State<AppState>,
    user: CurrentUser,
    Query(filter): Query<EntityFilter>,
) -> Result<Json<Vec<EntityRow>>, ApiError> {
    if let Some(library) = filter.library_id {
        require_role(&st.db, &user, library, READ).await?;
    }
    let rows = sqlx::query_as(
        "SELECT e.id, e.library_id, e.kind, e.name, e.status, \
           (SELECT count(DISTINCT m.document_id) FROM entity_mentions m \
             WHERE m.entity_id = e.id AND m.review_status <> 'rejected') AS documents, e.created_at \
         FROM entities e \
         JOIN library_members lm ON lm.library_id = e.library_id AND lm.user_id = $1 \
         WHERE ($2::uuid IS NULL OR e.library_id = $2) \
           AND ($3::text IS NULL OR e.normalized LIKE '%' || $3 || '%') \
         ORDER BY e.name, e.id LIMIT 200",
    )
    .bind(user.id)
    .bind(filter.library_id)
    .bind(filter.q.as_deref().map(analyze::normalize_name))
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows))
}
