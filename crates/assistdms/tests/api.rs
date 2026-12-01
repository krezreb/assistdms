//! Accounts, sessions and library scope over the HTTP API.

mod common;

use axum::http::StatusCode;
use common::{PW, call, login};
use serde_json::json;
use sqlx::PgPool;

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
    let app = assistdms::app(db, assistdms::Config::default());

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
    let app = assistdms::app(db, assistdms::Config::default());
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

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn set_password_creates_or_resets_and_signs_out(db: PgPool) {
    let (id, created) = assistdms::set_password(&db, "admin", PW, true)
        .await
        .unwrap();
    assert!(created);
    let app = assistdms::app(db.clone(), assistdms::Config::default());
    let old = login(&app, "admin").await;
    assert!(
        assistdms::set_password(&db, "Admin", "short", false)
            .await
            .is_err()
    );

    let new_pw = "another long password";
    let (same, created) = assistdms::set_password(&db, "Admin", new_pw, false)
        .await
        .unwrap();
    assert_eq!((same, created), (id, false));
    let (status, _) = call(&app, "GET", "/api/v1/me", Some(&old), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "old sessions are revoked");
    let creds = json!({ "username": "admin", "password": new_pw });
    let (status, me) = call(&app, "POST", "/api/v1/session", None, Some(creds)).await;
    assert_eq!(
        (status, me["is_admin"].as_bool()),
        (StatusCode::OK, Some(true)),
        "never demoted"
    );
}
