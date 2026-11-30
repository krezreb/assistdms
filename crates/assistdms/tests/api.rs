//! API checks against a real PostgreSQL. DATABASE_URL must point at a server where the
//! tests may create throwaway databases (see README).

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const PW: &str = "correct horse battery";

/// Cookie header value and CSRF token of a logged-in session.
type Session = (String, String);

async fn call(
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
    let res = app.clone().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(app: &Router, username: &str) -> Session {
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

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn auth_and_library_scope(db: PgPool) {
    for (name, admin) in [("alice", true), ("bob", true), ("carol", false)] {
        assistdms::create_user(&db, name, PW, admin).await.unwrap();
    }
    assert!(
        assistdms::create_user(&db, "dave", "too short", false)
            .await
            .is_err()
    );
    let app = assistdms::app(db, None);

    let wrong = json!({ "username": "alice", "password": "not the password" });
    let (s, err) = call(&app, "POST", "/api/v1/session", None, Some(wrong)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(err["status"], 401, "problem details: {err}");
    assert_eq!(
        call(&app, "GET", "/api/v1/me", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, "GET", "/api/v1/nope", None, None).await.0,
        StatusCode::NOT_FOUND
    );

    let alice = login(&app, "Alice").await; // usernames are case-insensitive
    let bob = login(&app, "bob").await;
    let carol = login(&app, "carol").await;

    let household = Some(json!({ "name": "Household" }));
    let no_csrf = (alice.0.clone(), String::new());
    let (s, _) = call(
        &app,
        "POST",
        "/api/v1/libraries",
        Some(&no_csrf),
        household.clone(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "CSRF token required");
    let (s, lib) = call(
        &app,
        "POST",
        "/api/v1/libraries",
        Some(&alice),
        household.clone(),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = call(&app, "POST", "/api/v1/libraries", Some(&carol), household).await;
    assert_eq!(
        s,
        StatusCode::FORBIDDEN,
        "only instance admins create libraries"
    );

    // Instance admin bob is not a member: he neither sees nor manages alice's library.
    let lib_id = lib["id"].as_str().unwrap();
    let members = |user: &str| format!("/api/v1/libraries/{lib_id}/members/{user}");
    let viewer = Some(json!({ "role": "viewer" }));
    assert_eq!(
        call(&app, "GET", "/api/v1/libraries", Some(&bob), None)
            .await
            .1,
        json!([])
    );
    let (s, _) = call(&app, "PUT", &members("bob"), Some(&bob), viewer.clone()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Sharing, role checks and revocation.
    let (s, _) = call(&app, "PUT", &members("carol"), Some(&alice), viewer.clone()).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, me) = call(&app, "GET", "/api/v1/me", Some(&carol), None).await;
    let expected = json!([{ "id": lib_id, "name": "Household", "role": "viewer" }]);
    assert_eq!(me["libraries"], expected);
    let (s, _) = call(&app, "PUT", &members("bob"), Some(&carol), viewer).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "viewers cannot manage members");
    let (s, _) = call(&app, "DELETE", &members("alice"), Some(&alice), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "last admin stays");
    let (s, _) = call(&app, "DELETE", &members("carol"), Some(&alice), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        call(&app, "GET", "/api/v1/libraries", Some(&carol), None)
            .await
            .1,
        json!([])
    );

    // Logout revokes the session server-side.
    let (s, _) = call(&app, "DELETE", "/api/v1/session", Some(&alice), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = call(&app, "GET", "/api/v1/me", Some(&alice), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn failed_logins_are_throttled(db: PgPool) {
    assistdms::create_user(&db, "erin", PW, false)
        .await
        .unwrap();
    let app = assistdms::app(db, None);
    let attempt = |password: &str| {
        let body = json!({ "username": "erin", "password": password });
        call(&app, "POST", "/api/v1/session", None, Some(body))
    };
    for _ in 0..10 {
        assert_eq!(
            attempt("not the password").await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(attempt(PW).await.0, StatusCode::TOO_MANY_REQUESTS);
}
