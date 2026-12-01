//! Local accounts, opaque DB-backed sessions, CSRF and login throttling (SPEC.md §13.1).

use std::{
    collections::HashMap,
    fmt::Write,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{
        SaltString,
        rand_core::{OsRng, RngCore},
    },
};
use axum::{
    Json,
    extract::{FromRequestParts, State},
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    ApiError, AppState, audit,
    libraries::{Membership, my_libraries},
};

const COOKIE: &str = "__Host-session";
const SESSION_DAYS: i32 = 14;
const MIN_PASSWORD_CHARS: usize = 12;
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Unknown usernames still cost one Argon2 verification, so timing does not reveal which exist.
static DUMMY_HASH: LazyLock<String> =
    LazyLock::new(|| hash_password("timing-equalizer").expect("argon2 hashing works"));

/// The authenticated caller. Extracting it also enforces CSRF on state-changing requests.
#[derive(FromRow)]
pub struct CurrentUser {
    pub id: Uuid,
    username: String,
    pub is_admin: bool,
    csrf_token: String,
    session_id: Uuid,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        let unauthorized = ApiError(StatusCode::UNAUTHORIZED, "login required");
        let token = session_token(&parts.headers).ok_or(unauthorized)?;
        let user: CurrentUser = sqlx::query_as(
            "SELECT u.id, u.username, u.is_admin, s.csrf_token, s.id AS session_id \
             FROM sessions s JOIN users u ON u.id = s.user_id \
             WHERE s.token_hash = $1 AND s.expires_at > now()",
        )
        .bind(token_hash(token))
        .fetch_optional(&st.db)
        .await?
        .ok_or(unauthorized)?;
        let sent = parts
            .headers
            .get("x-csrf-token")
            .map_or(&b""[..], |v| v.as_bytes());
        if !parts.method.is_safe() && !constant_time_eq(sent, user.csrf_token.as_bytes()) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "missing or invalid CSRF token",
            ));
        }
        Ok(user)
    }
}

#[derive(Serialize)]
pub struct Me {
    id: Uuid,
    username: String,
    is_admin: bool,
    csrf_token: String,
    libraries: Vec<Membership>,
}

async fn me_of(db: &PgPool, user: CurrentUser) -> Result<Me, ApiError> {
    Ok(Me {
        libraries: my_libraries(db, user.id).await?,
        id: user.id,
        username: user.username,
        is_admin: user.is_admin,
        csrf_token: user.csrf_token,
    })
}

pub async fn me(State(st): State<AppState>, user: CurrentUser) -> Result<Json<Me>, ApiError> {
    Ok(Json(me_of(&st.db, user).await?))
}

#[derive(Deserialize)]
pub struct Credentials {
    username: String,
    password: String,
}

#[derive(FromRow)]
struct LoginRow {
    id: Uuid,
    username: String,
    password_hash: String,
    is_admin: bool,
}

pub async fn login(
    State(st): State<AppState>,
    Json(creds): Json<Credentials>,
) -> Result<Response, ApiError> {
    let key = creds.username.to_lowercase();
    if st.login_limiter.blocked(&key) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "too many failed logins, try again later",
        ));
    }
    let row: Option<LoginRow> = sqlx::query_as(
        "SELECT id, username, password_hash, is_admin FROM users WHERE lower(username) = $1",
    )
    .bind(&key)
    .fetch_optional(&st.db)
    .await?;
    let hash = row.as_ref().map(|r| r.password_hash.clone());
    let valid = tokio::task::spawn_blocking(move || {
        verify_password(hash.as_deref().unwrap_or(&DUMMY_HASH), &creds.password)
    })
    .await?;
    let user = match row {
        Some(user) if valid => user,
        other => {
            st.login_limiter.record_failure(&key);
            let target = other.map(|u| u.id);
            audit(&st.db, None, "login.failed", None, target, json!({})).await?;
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "invalid username or password",
            ));
        }
    };
    st.login_limiter.clear(&key);

    let (token, csrf_token) = (random_token(), random_token());
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM sessions WHERE expires_at <= now()")
        .execute(&mut *tx)
        .await?;
    let session_id: Uuid = sqlx::query_scalar(
        "INSERT INTO sessions (user_id, token_hash, csrf_token, expires_at) \
         VALUES ($1, $2, $3, now() + make_interval(days => $4)) RETURNING id",
    )
    .bind(user.id)
    .bind(token_hash(&token))
    .bind(&csrf_token)
    .bind(SESSION_DAYS)
    .fetch_one(&mut *tx)
    .await?;
    audit(&mut *tx, Some(user.id), "login", None, None, json!({})).await?;
    tx.commit().await?;

    let current = CurrentUser {
        id: user.id,
        username: user.username,
        is_admin: user.is_admin,
        csrf_token,
        session_id,
    };
    let cookie = format!(
        "{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}",
        SESSION_DAYS * 86_400
    );
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(me_of(&st.db, current).await?),
    )
        .into_response())
}

pub async fn logout(State(st): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(user.session_id)
        .execute(&st.db)
        .await?;
    audit(&st.db, Some(user.id), "logout", None, None, json!({})).await?;
    let cookie = format!("{COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0");
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

/// Creates a local account; used by the `create-user` CLI (no HTTP sign-up exists).
pub async fn create_user(
    db: &PgPool,
    username: &str,
    password: &str,
    is_admin: bool,
) -> anyhow::Result<Uuid> {
    anyhow::ensure!(
        password.chars().count() >= MIN_PASSWORD_CHARS,
        "password must be at least {MIN_PASSWORD_CHARS} characters"
    );
    let password = password.to_owned();
    let hash = tokio::task::spawn_blocking(move || hash_password(&password)).await??;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, is_admin) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(username)
    .bind(hash)
    .bind(is_admin)
    .fetch_one(db)
    .await?;
    audit(
        db,
        None,
        "user.create",
        None,
        Some(id),
        json!({ "is_admin": is_admin }),
    )
    .await?;
    Ok(id)
}

/// Sets a user's password, creating the user if needed (`set-password` CLI). Existing sessions
/// of that user are revoked. `admin` makes the user an instance admin; it never demotes.
/// Returns the user id and whether the user was created.
pub async fn set_password(
    db: &PgPool,
    username: &str,
    password: &str,
    admin: bool,
) -> anyhow::Result<(Uuid, bool)> {
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE lower(username) = lower($1)")
            .bind(username)
            .fetch_optional(db)
            .await?;
    let Some(id) = existing else {
        return Ok((create_user(db, username, password, admin).await?, true));
    };
    anyhow::ensure!(
        password.chars().count() >= MIN_PASSWORD_CHARS,
        "password must be at least {MIN_PASSWORD_CHARS} characters"
    );
    let password = password.to_owned();
    let hash = tokio::task::spawn_blocking(move || hash_password(&password)).await??;
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE users SET password_hash = $2, is_admin = is_admin OR $3 WHERE id = $1")
        .bind(id)
        .bind(hash)
        .bind(admin)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        None,
        "user.set_password",
        None,
        Some(id),
        json!({ "made_admin": admin }),
    )
    .await?;
    tx.commit().await?;
    Ok((id, false))
}

/// Failed logins per username.
// ponytail: in-process map; move to PostgreSQL if the API ever runs as several replicas.
// Anyone can lock a username out for FAILURE_WINDOW; acceptable on a household LAN.
#[derive(Clone, Default)]
pub struct LoginLimiter(Arc<Mutex<HashMap<String, (u32, Instant)>>>);

impl LoginLimiter {
    fn blocked(&self, key: &str) -> bool {
        let mut failures = self.0.lock().unwrap();
        failures.retain(|_, (_, first)| first.elapsed() < FAILURE_WINDOW);
        failures.get(key).is_some_and(|(n, _)| *n >= MAX_FAILURES)
    }

    fn record_failure(&self, key: &str) {
        let mut failures = self.0.lock().unwrap();
        failures
            .entry(key.to_owned())
            .or_insert((0, Instant::now()))
            .0 += 1;
    }

    fn clear(&self, key: &str) {
        self.0.lock().unwrap().remove(key);
    }
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(anyhow::Error::msg)?;
    Ok(hash.to_string())
}

fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}
