//! Shared helpers for API tests. DATABASE_URL must point at a PostgreSQL server where the
//! tests may create throwaway databases (see README).
#![allow(dead_code)]

use std::{fs, path::PathBuf, time::Duration};

use assistdms::{Config, jobs};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

pub const PW: &str = "correct horse battery";

/// Cookie header value and CSRF token of a logged-in session.
pub type Session = (String, String);

pub async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    session: Option<&Session>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some((cookie, csrf)) = session {
        req = req
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf);
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    respond(app, req.unwrap()).await
}

/// Sends raw bytes, e.g. a file upload.
pub async fn send_bytes(
    app: &Router,
    uri: &str,
    session: &Session,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::COOKIE, &session.0)
        .header("x-csrf-token", &session.1)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    respond(app, req).await
}

async fn respond(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn login(app: &Router, username: &str) -> Session {
    let body = json!({ "username": username, "password": PW }).to_string();
    let req = Request::post("/api/v1/session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    for attr in ["HttpOnly", "Secure", "SameSite=Strict"] {
        assert!(cookie.contains(attr), "{cookie}");
    }
    let me: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), usize::MAX).await.unwrap()).unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    (cookie, me["csrf_token"].as_str().unwrap().to_owned())
}

/// Sends a request with extra headers and returns status, headers and the raw body.
pub async fn raw(
    app: &Router,
    method: &str,
    uri: &str,
    session: &Session,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &session.0)
        .header("x-csrf-token", &session.1);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let res = app.clone().oneshot(req.unwrap()).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, headers, bytes.to_vec())
}

pub const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

pub struct Setup {
    pub db: PgPool,
    pub app: Router,
    pub cfg: Config,
    pub root: PathBuf,
    pub alice: Session,
    pub library: String,
}

/// Alice's library with an archive source holding `files` from the fixtures, scanned.
pub async fn setup(db: &PgPool, files: &[&str], tweak: impl FnOnce(&mut Config)) -> Setup {
    let root = std::env::temp_dir().join(format!("assistdms-test-{}", Uuid::new_v4()));
    fs::create_dir_all(root.join("archive")).unwrap();
    for file in files {
        fs::copy(
            format!("{FIXTURES}/{file}"),
            root.join("archive").join(file),
        )
        .unwrap();
    }
    let mut cfg = Config {
        mounts: [("nas".to_owned(), root.clone())].into(),
        settle: Duration::ZERO,
        cache_dir: root.join("cache"),
        ..Config::default()
    };
    tweak(&mut cfg);
    assistdms::create_user(db, "alice", PW, true).await.unwrap();
    let app = assistdms::app(db.clone(), cfg.clone());
    let alice = login(&app, "alice").await;
    let lib = json!({ "name": "Household" });
    let (_, lib) = call(&app, "POST", "/api/v1/libraries", Some(&alice), Some(lib)).await;
    let library = lib["id"].as_str().unwrap().to_owned();
    let source = json!({ "library_id": library, "name": "Archive", "kind": "archive", "mount": "nas", "path": "archive" });
    let (status, _) = call(&app, "POST", "/api/v1/sources", Some(&alice), Some(source)).await;
    assert_eq!(status, StatusCode::CREATED);
    Setup {
        db: db.clone(),
        app,
        cfg,
        root,
        alice,
        library,
    }
}

impl Setup {
    /// Runs queued jobs (scans, then extractions) until none are due.
    pub async fn work(&self) {
        while jobs::work_once(&self.db, &self.cfg).await.unwrap() {}
    }

    pub async fn get(&self, uri: &str) -> Value {
        let (status, body) = call(&self.app, "GET", uri, Some(&self.alice), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    }

    pub async fn search(&self, session: &Session, query: &str) -> Vec<Value> {
        self.search_mode(session, query, "hybrid").await["results"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Full search response: results, next_cursor, mode used and warnings.
    pub async fn search_mode(&self, session: &Session, query: &str, mode: &str) -> Value {
        let body = json!({ "query": query, "mode": mode });
        let (status, res) = call(
            &self.app,
            "POST",
            "/api/v1/search",
            Some(session),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{res}");
        res
    }

    /// Document id by title (the file name for scanned files).
    pub async fn doc(&self, title: &str) -> String {
        let docs = self.get("/api/v1/documents").await;
        let doc = docs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["title"] == title);
        doc.unwrap_or_else(|| panic!("no {title} in {docs}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
