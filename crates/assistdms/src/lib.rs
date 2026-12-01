//! AssistDMS server: HTTP API, local accounts, library scope and the file catalog.

pub mod analyze;
mod assistant;
mod auth;
mod documents;
pub mod embeddings;
pub mod extract;
pub mod filing;
mod inbox;
pub mod jobs;
mod libraries;
mod review;
pub mod scan;
mod sources;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool, migrate::Migrator};
use tower_http::{
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};
use uuid::Uuid;

pub use auth::{create_user, set_password};

pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

const CSP: &str = "default-src 'self'; img-src 'self' data: blob:; object-src 'none'; \
                   base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

/// Runtime settings, from environment variables (see README).
#[derive(Clone, Debug)]
pub struct Config {
    /// Operator-provisioned mount alias -> container path. Sources reference aliases only.
    pub mounts: BTreeMap<String, PathBuf>,
    /// Built Vue app; `None` serves the API only.
    pub static_dir: Option<PathBuf>,
    /// A file must be unmodified this long before it is hashed.
    pub settle: Duration,
    /// How long a vanished file stays available before it is marked missing.
    pub missing_grace: Duration,
    /// Largest file accepted for upload or extraction.
    pub max_file_bytes: u64,
    /// Documents with more pages fail extraction as oversize.
    pub max_pages: u32,
    /// Page previews; written by the worker, read by the web server.
    pub cache_dir: PathBuf,
    /// Local Ollama endpoint for embeddings, e.g. `http://ollama:11434`.
    pub ollama_url: Option<String>,
    /// Embedding model the worker builds, e.g. `qwen3-embedding:0.6b`.
    pub embed_model: Option<String>,
    /// Instruction model for classification and extraction, e.g. `qwen3:4b`.
    pub chat_model: Option<String>,
    /// Model for assistant answers; `chat_model` if unset (e.g. `qwen3:8b` on a GPU).
    pub ask_model: Option<String>,
    /// Context window for assistant answers, in tokens (SPEC.md §10.2 starts at 4096).
    pub ask_context: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mounts: BTreeMap::new(),
            static_dir: None,
            settle: Duration::from_secs(30),
            missing_grace: Duration::from_secs(24 * 3600),
            max_file_bytes: 250 << 20,
            max_pages: 500,
            cache_dir: std::env::temp_dir().join("assistdms-cache"),
            ollama_url: None,
            embed_model: None,
            chat_model: None,
            ask_model: None,
            ask_context: 4096,
        }
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let mut cfg = Config::default();
        for pair in std::env::var("MOUNTS").unwrap_or_default().split(',') {
            if pair.trim().is_empty() {
                continue;
            }
            let (name, path) = pair
                .split_once('=')
                .context("MOUNTS looks like name=/path,...")?;
            cfg.mounts.insert(name.trim().into(), path.trim().into());
        }
        cfg.static_dir = std::env::var_os("STATIC_DIR").map(PathBuf::from);
        let number = |name: &str, default: u64| -> anyhow::Result<u64> {
            std::env::var(name).map_or(Ok(default), |v| {
                v.parse().with_context(|| format!("invalid {name}"))
            })
        };
        cfg.settle = Duration::from_secs(number("SETTLE_SECONDS", 30)?);
        cfg.missing_grace = Duration::from_secs(number("MISSING_GRACE_SECONDS", 24 * 3600)?);
        cfg.max_file_bytes = number("MAX_FILE_MIB", 250)? << 20;
        cfg.max_pages = number("MAX_PAGES", 500)?
            .try_into()
            .context("invalid MAX_PAGES")?;
        if let Some(dir) = std::env::var_os("CACHE_DIR") {
            cfg.cache_dir = dir.into();
        }
        let set = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        cfg.ollama_url = set("OLLAMA_URL").map(|u| u.trim_end_matches('/').to_owned());
        cfg.embed_model = set("EMBED_MODEL");
        cfg.chat_model = set("CHAT_MODEL");
        cfg.ask_model = set("ASK_MODEL");
        cfg.ask_context = number("ASK_CONTEXT_TOKENS", 4096)?
            .clamp(2048, 131_072)
            .try_into()
            .context("invalid ASK_CONTEXT_TOKENS")?;
        Ok(cfg)
    }
}

#[derive(Clone)]
struct AppState {
    db: PgPool,
    cfg: Arc<Config>,
    login_limiter: auth::LoginLimiter,
}

/// The whole HTTP surface.
pub fn app(db: PgPool, cfg: Config) -> Router {
    let static_dir = cfg.static_dir.clone();
    let state = AppState {
        db,
        cfg: Arc::new(cfg),
        login_limiter: Default::default(),
    };
    let api = Router::new()
        .route("/v1/health/live", get(|| async { StatusCode::NO_CONTENT }))
        .route("/v1/health/ready", get(ready))
        .route("/v1/instance", get(instance))
        .route("/v1/session", post(auth::login).delete(auth::logout))
        .route("/v1/me", get(auth::me))
        .route(
            "/v1/libraries",
            get(libraries::list).post(libraries::create),
        )
        .route(
            "/v1/libraries/{id}/members/{username}",
            put(libraries::set_member).delete(libraries::remove_member),
        )
        .route("/v1/mounts", get(sources::mounts))
        .route("/v1/folders", get(sources::folders))
        .route("/v1/sources", get(sources::list).post(sources::create))
        .route("/v1/sources/{id}", delete(sources::remove))
        .route("/v1/sources/{id}/scan", post(sources::scan))
        .route("/v1/inboxes/{id}/items", get(inbox::items))
        .route("/v1/inboxes/{id}", patch(inbox::update_inbox))
        .route("/v1/inbox-items/{id}/proposals", post(inbox::regenerate))
        .route("/v1/filing-proposals/{id}", patch(inbox::edit_proposal))
        .route("/v1/filing-proposals/{id}/decision", post(inbox::decide))
        .route("/v1/filing-operations", get(inbox::operations))
        .route("/v1/filing-operations/{id}/undo", post(inbox::undo))
        .route("/v1/filing-operations/{id}/retry", post(inbox::retry))
        .route(
            "/v1/filing-rules",
            get(inbox::rules).post(inbox::create_rule),
        )
        .route(
            "/v1/filing-rules/{id}",
            patch(inbox::update_rule).delete(inbox::delete_rule),
        )
        .route("/v1/filing-rules/{id}/dry-run", post(inbox::dry_run))
        .route("/v1/inboxes/{id}/uploads", post(sources::upload))
        .route("/v1/documents", get(documents::list))
        .route(
            "/v1/documents/{id}",
            get(documents::detail).patch(documents::update),
        )
        .route("/v1/documents/{id}/reprocess", post(documents::reprocess))
        .route(
            "/v1/documents/{id}/revisions/{revision}/original",
            get(documents::original),
        )
        .route(
            "/v1/documents/{id}/revisions/{revision}/pages/{page}",
            get(documents::page),
        )
        .route(
            "/v1/documents/{id}/revisions/{revision}/pages/{page}/preview",
            get(documents::preview),
        )
        .route("/v1/search", post(documents::search))
        .route("/v1/ask", post(assistant::ask))
        .route("/v1/documents/{id}/facts", post(review::add_fact))
        .route("/v1/facts/{id}/review", post(review::review_fact))
        .route("/v1/mentions/{id}/review", post(review::review_mention))
        .route("/v1/review", get(review::pending))
        .route("/v1/entities", get(review::entities))
        .route("/v1/document-types", get(review::document_types))
        .route("/v1/embedding-models", get(embeddings::list_models))
        .route(
            "/v1/embedding-models/{id}/activate",
            post(embeddings::activate_model),
        )
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "no such endpoint") })
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .with_state(state);

    let mut app = Router::new().nest("/api", api);
    if let Some(dir) = static_dir {
        // Unknown paths get index.html so client-side routes survive a reload.
        let index = ServeFile::new(dir.join("index.html"));
        app = app.fallback_service(ServeDir::new(dir).fallback(index));
    }
    // Handlers may set a stricter policy (originals get `sandbox`).
    app.layer(SetResponseHeaderLayer::if_not_present(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    ))
    .layer(SetResponseHeaderLayer::overriding(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ))
    .layer(SetResponseHeaderLayer::overriding(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    ))
    .layer(
        TraceLayer::new_for_http().make_span_with(|req: &Request<axum::body::Body>| {
            let id = req.headers().get("x-request-id").and_then(|v| v.to_str().ok());
            tracing::info_span!("http", method = %req.method(), path = req.uri().path(), request_id = id)
        }),
    )
    .layer(PropagateRequestIdLayer::x_request_id())
    .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
}

async fn ready(State(st): State<AppState>) -> StatusCode {
    match sqlx::query("SELECT 1").execute(&st.db).await {
        Ok(_) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn instance(State(st): State<AppState>) -> Result<Json<Value>, ApiError> {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM instance")
        .fetch_one(&st.db)
        .await?;
    Ok(Json(json!({ "instance_id": id, "api_version": "v1" })))
}

async fn audit(
    db: impl PgExecutor<'_>,
    actor: Option<Uuid>,
    action: &str,
    library: Option<Uuid>,
    target: Option<Uuid>,
    details: Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (actor_id, action, library_id, target_id, details) \
         VALUES ($1, $2, $3, $4, $5::jsonb)",
    )
    .bind(actor)
    .bind(action)
    .bind(library)
    .bind(target)
    .bind(details.to_string())
    .execute(db)
    .await?;
    Ok(())
}

/// Problem-details error (RFC 9457). Internal causes are logged, never returned.
#[derive(Debug, Clone, Copy)]
struct ApiError(StatusCode, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "type": "about:blank",
            "title": self.0.canonical_reason(),
            "status": self.0.as_u16(),
            "detail": self.1,
        });
        (
            self.0,
            [(header::CONTENT_TYPE, "application/problem+json")],
            body.to_string(),
        )
            .into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(err: E) -> Self {
        tracing::error!(error = format!("{:#}", err.into()), "request failed");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}
