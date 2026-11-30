//! AssistDMS server: HTTP API, local accounts and library scope (SPEC.md §12, §13.1).

mod auth;
mod libraries;

use std::path::PathBuf;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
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

pub use auth::create_user;

pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

const CSP: &str = "default-src 'self'; img-src 'self' data: blob:; object-src 'none'; \
                   base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

#[derive(Clone)]
struct AppState {
    db: PgPool,
    login_limiter: auth::LoginLimiter,
}

/// The whole HTTP surface. `static_dir` holds the built Vue app; `None` serves the API only.
pub fn app(db: PgPool, static_dir: Option<PathBuf>) -> Router {
    let state = AppState {
        db,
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
    app.layer(SetResponseHeaderLayer::overriding(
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
