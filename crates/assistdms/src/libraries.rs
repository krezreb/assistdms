//! Libraries are the security boundary: every query is scoped by membership (SPEC.md §13.1).

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgExecutor, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{ApiError, AppState, audit, auth::CurrentUser};

#[derive(Serialize, FromRow)]
pub struct Membership {
    id: Uuid,
    name: String,
    role: String,
}

pub async fn my_libraries(db: &PgPool, user_id: Uuid) -> sqlx::Result<Vec<Membership>> {
    sqlx::query_as(
        "SELECT l.id, l.name, m.role FROM libraries l \
         JOIN library_members m ON m.library_id = l.id \
         WHERE m.user_id = $1 ORDER BY l.name, l.id",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
}

pub async fn list(
    State(st): State<AppState>,
    user: CurrentUser,
) -> Result<Json<Vec<Membership>>, ApiError> {
    Ok(Json(my_libraries(&st.db, user.id).await?))
}

#[derive(Deserialize)]
pub struct NewLibrary {
    name: String,
}

pub async fn create(
    State(st): State<AppState>,
    user: CurrentUser,
    Json(new): Json<NewLibrary>,
) -> Result<(StatusCode, Json<Membership>), ApiError> {
    if !user.is_admin {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "only instance admins can create libraries",
        ));
    }
    let name = new.name.trim();
    if !(1..=200).contains(&name.chars().count()) {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "name must be 1 to 200 characters",
        ));
    }
    let mut tx = st.db.begin().await?;
    let id: Uuid = sqlx::query_scalar("INSERT INTO libraries (name) VALUES ($1) RETURNING id")
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO library_members (library_id, user_id, role) VALUES ($1, $2, 'admin')")
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        Some(user.id),
        "library.create",
        Some(id),
        None,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    let created = Membership {
        id,
        name: name.to_owned(),
        role: "admin".into(),
    };
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Editor,
    Viewer,
}

#[derive(Deserialize)]
pub struct MemberRole {
    role: Role,
}

pub async fn set_member(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((library_id, username)): Path<(Uuid, String)>,
    Json(body): Json<MemberRole>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    lock_as_admin(&mut tx, &user, library_id).await?;
    let member: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE lower(username) = lower($1)")
        .bind(&username)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "user not found"))?;
    let role = serde_json::to_value(body.role)?;
    sqlx::query(
        "INSERT INTO library_members (library_id, user_id, role) VALUES ($1, $2, $3) \
         ON CONFLICT (library_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(library_id)
    .bind(member)
    .bind(role.as_str())
    .execute(&mut *tx)
    .await?;
    let details = json!({ "role": role });
    finish_member_change(tx, &user, library_id, member, "library.member.set", details).await
}

pub async fn remove_member(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((library_id, username)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    let mut tx = st.db.begin().await?;
    lock_as_admin(&mut tx, &user, library_id).await?;
    let member: Uuid = sqlx::query_scalar(
        "DELETE FROM library_members m USING users u \
         WHERE m.library_id = $1 AND m.user_id = u.id AND lower(u.username) = lower($2) \
         RETURNING m.user_id",
    )
    .bind(library_id)
    .bind(&username)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "member not found"))?;
    finish_member_change(
        tx,
        &user,
        library_id,
        member,
        "library.member.remove",
        json!({}),
    )
    .await
}

/// Requires one of `allowed` roles in the library. Non-members get 404, so the existence of
/// other libraries does not leak.
pub async fn require_role(
    db: impl PgExecutor<'_>,
    user: &CurrentUser,
    library_id: Uuid,
    allowed: &[&str],
) -> Result<(), ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM library_members WHERE library_id = $1 AND user_id = $2",
    )
    .bind(library_id)
    .bind(user.id)
    .fetch_optional(db)
    .await?;
    match role {
        Some(role) if allowed.contains(&role.as_str()) => Ok(()),
        Some(_) => Err(ApiError(
            StatusCode::FORBIDDEN,
            "your library role does not allow this",
        )),
        None => Err(ApiError(StatusCode::NOT_FOUND, "not found")),
    }
}

/// Requires the caller to be a library admin, and locks the library row so concurrent
/// membership changes cannot remove its last admin. Non-members get 404, so the
/// existence of other libraries does not leak.
async fn lock_as_admin(
    conn: &mut PgConnection,
    user: &CurrentUser,
    library_id: Uuid,
) -> Result<(), ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT m.role FROM libraries l \
         JOIN library_members m ON m.library_id = l.id AND m.user_id = $2 \
         WHERE l.id = $1 FOR UPDATE OF l",
    )
    .bind(library_id)
    .bind(user.id)
    .fetch_optional(&mut *conn)
    .await?;
    match role.as_deref() {
        Some("admin") => Ok(()),
        Some(_) => Err(ApiError(
            StatusCode::FORBIDDEN,
            "library admin role required",
        )),
        None => Err(ApiError(StatusCode::NOT_FOUND, "library not found")),
    }
}

async fn finish_member_change(
    mut tx: Transaction<'_, Postgres>,
    user: &CurrentUser,
    library_id: Uuid,
    member: Uuid,
    action: &str,
    details: Value,
) -> Result<StatusCode, ApiError> {
    let admins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM library_members WHERE library_id = $1 AND role = 'admin'",
    )
    .bind(library_id)
    .fetch_one(&mut *tx)
    .await?;
    if admins == 0 {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "a library needs at least one admin",
        ));
    }
    audit(
        &mut *tx,
        Some(user.id),
        action,
        Some(library_id),
        Some(member),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
