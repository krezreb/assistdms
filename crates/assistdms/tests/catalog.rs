//! Catalog behaviour against real files and PostgreSQL: revisions, duplicates, renames,
//! missing files, source outages, inbox intake, uploads and job leases (SPEC.md AC-02,
//! AC-03, AC-05, AC-18, AC-28).

mod common;

use std::{fs, path::PathBuf, time::Duration};

use assistdms::{Config, jobs, scan};
use axum::{Router, http::StatusCode};
use common::{PW, Session, call, login, send_bytes};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const PDF_A: &[u8] = b"%PDF-1.7 alpha";
const PDF_B: &[u8] = b"%PDF-1.7 beta, longer";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nimage";

struct Setup {
    app: Router,
    cfg: Config,
    root: PathBuf,
    alice: Session,
    library: String,
}

/// User alice (instance admin), one library, and mount `nas` on a fresh temp folder.
async fn setup(db: &PgPool) -> Setup {
    let root = std::env::temp_dir().join(format!("assistdms-test-{}", Uuid::new_v4()));
    fs::create_dir_all(root.join("archive/sub")).unwrap();
    fs::create_dir_all(root.join("inbox")).unwrap();
    let cfg = Config {
        mounts: [("nas".to_owned(), root.clone())].into(),
        settle: Duration::ZERO,
        missing_grace: Duration::ZERO,
        ..Config::default()
    };
    assistdms::create_user(db, "alice", PW, true).await.unwrap();
    let app = assistdms::app(db.clone(), cfg.clone());
    let alice = login(&app, "alice").await;
    let lib = json!({ "name": "Household" });
    let (_, lib) = call(&app, "POST", "/api/v1/libraries", Some(&alice), Some(lib)).await;
    let library = lib["id"].as_str().unwrap().to_owned();
    Setup {
        app,
        cfg,
        root,
        alice,
        library,
    }
}

impl Setup {
    async fn add_source(&self, kind: &str, path: &str) -> (StatusCode, Value) {
        let body = json!({ "library_id": self.library, "name": path, "kind": kind, "mount": "nas", "path": path });
        call(
            &self.app,
            "POST",
            "/api/v1/sources",
            Some(&self.alice),
            Some(body),
        )
        .await
    }

    async fn get(&self, uri: &str) -> Value {
        let (status, body) = call(&self.app, "GET", uri, Some(&self.alice), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    }
}

async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

async fn last_scan(db: &PgPool, source: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT status, error FROM scan_runs WHERE source_id = $1 ORDER BY started_at DESC LIMIT 1",
    )
    .bind(source)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn location_state(db: &PgPool, rel_path: &str) -> String {
    sqlx::query_scalar("SELECT state FROM file_locations WHERE rel_path = $1")
        .bind(rel_path)
        .fetch_one(db)
        .await
        .unwrap()
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn scans_track_revisions_duplicates_renames_and_missing_files(db: PgPool) {
    let s = setup(&db).await;
    assert_eq!(s.get("/api/v1/mounts").await, json!(["nas"]));
    let (status, source) = s.add_source("archive", "archive").await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source: Uuid = source["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        s.add_source("archive", "archive/sub").await.0,
        StatusCode::CONFLICT,
        "nested source"
    );
    assert_eq!(
        s.add_source("archive", "../etc").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let dir = s.root.join("archive");
    fs::write(dir.join("a.pdf"), PDF_A).unwrap();
    fs::write(dir.join("sub/copy.pdf"), PDF_A).unwrap(); // same bytes: one document
    fs::write(dir.join("photo.png"), PNG).unwrap();
    fs::write(dir.join("fake.pdf"), b"not really a pdf").unwrap(); // fails magic check
    for ignored in [
        "notes.txt",
        ".hidden.pdf",
        "download.pdf.part",
        "x.crdownload",
    ] {
        fs::write(dir.join(ignored), PDF_B).unwrap();
    }
    let scan = || scan::scan_source(&db, &s.cfg, source);

    scan().await.unwrap();
    assert_eq!(last_scan(&db, source).await.0, "complete");
    assert_eq!(count(&db, "SELECT count(*) FROM documents").await, 2);
    assert_eq!(
        count(&db, "SELECT count(*) FROM document_revisions").await,
        2
    );
    assert_eq!(count(&db, "SELECT count(*) FROM file_locations").await, 3);
    let docs = s.get("/api/v1/documents").await;
    assert_eq!(docs.as_array().unwrap().len(), 2);

    // AC-02: rescanning unchanged files creates nothing new.
    scan().await.unwrap();
    assert_eq!(
        count(&db, "SELECT count(*) FROM document_revisions").await,
        2
    );
    assert_eq!(count(&db, "SELECT count(*) FROM file_locations").await, 3);

    // A rename keeps the document; the old path goes missing only after two complete scans.
    fs::rename(dir.join("sub/copy.pdf"), dir.join("sub/renamed.pdf")).unwrap();
    scan().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM documents").await, 2);
    assert_eq!(location_state(&db, "sub/copy.pdf").await, "available");

    // Modified bytes become a new revision of the same document.
    fs::write(dir.join("a.pdf"), PDF_B).unwrap();
    scan().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM documents").await, 2);
    assert_eq!(
        count(&db, "SELECT count(*) FROM document_revisions").await,
        3
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM documents d JOIN file_locations l ON l.rel_path = 'a.pdf' \
                    JOIN document_revisions r ON r.id = l.revision_id WHERE r.document_id = d.id \
                    AND d.current_revision_id = r.id"
        )
        .await,
        1
    );
    assert_eq!(location_state(&db, "sub/copy.pdf").await, "missing");
    assert_eq!(location_state(&db, "sub/renamed.pdf").await, "available");

    // AC-03: an unmounted or emptied source never marks files missing.
    let available = "SELECT count(*) FROM file_locations WHERE state = 'available'";
    let before = count(&db, available).await;
    fs::rename(&dir, s.root.join("away")).unwrap();
    scan().await.unwrap();
    assert_eq!(last_scan(&db, source).await.0, "failed");
    fs::create_dir(&dir).unwrap();
    scan().await.unwrap();
    let (status, error) = last_scan(&db, source).await;
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("empty"));
    scan().await.unwrap();
    assert_eq!(count(&db, available).await, before);
    fs::remove_dir(&dir).unwrap();
    fs::rename(s.root.join("away"), &dir).unwrap();
    scan().await.unwrap();
    assert_eq!(last_scan(&db, source).await.0, "complete");
    assert_eq!(count(&db, available).await, before);

    // AC-18: scanning never changed a byte.
    assert_eq!(fs::read(dir.join("a.pdf")).unwrap(), PDF_B);
    assert_eq!(fs::read(dir.join("photo.png")).unwrap(), PNG);
    let sources = s.get("/api/v1/sources").await;
    assert_eq!(sources[0]["last_scan_status"], "complete");
    assert_eq!(sources[0]["missing"], 1);
    fs::remove_dir_all(&s.root).unwrap();
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn inbox_takes_each_file_once_and_stores_uploads_safely(db: PgPool) {
    let s = setup(&db).await;
    let (_, inbox) = s.add_source("inbox", "inbox").await;
    let inbox: Uuid = inbox["id"].as_str().unwrap().parse().unwrap();
    let (_, archive) = s.add_source("archive", "archive").await;
    let items_uri = format!("/api/v1/inboxes/{inbox}/items");
    let dir = s.root.join("inbox");

    fs::write(dir.join("scan1.pdf"), PDF_A).unwrap();
    fs::write(dir.join("big.pdf.crdownload"), PDF_B).unwrap();
    scan::scan_source(&db, &s.cfg, inbox).await.unwrap();
    scan::scan_source(&db, &s.cfg, inbox).await.unwrap();
    let items = s.get(&items_uri).await;
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["state"], "discovered");

    // Changed bytes are a new candidate; the old item is superseded.
    fs::write(dir.join("scan1.pdf"), PDF_B).unwrap();
    scan::scan_source(&db, &s.cfg, inbox).await.unwrap();
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state FROM inbox_items ORDER BY created_at, state")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(states, ["superseded", "discovered"]);

    // A file still being written (recent mtime) waits for the settle interval.
    let slow = Config {
        settle: Duration::from_secs(3600),
        ..s.cfg.clone()
    };
    fs::write(dir.join("growing.pdf"), b"%PDF-1.7 still writing").unwrap();
    scan::scan_source(&db, &slow, inbox).await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM inbox_items").await, 2);
    fs::remove_file(dir.join("growing.pdf")).unwrap();

    // Uploads get a generated name, keep the client name as title, and enter once.
    let upload_uri = format!("/api/v1/inboxes/{inbox}/uploads?name=Tax%20letter.pdf");
    let (status, created) = send_bytes(&s.app, &upload_uri, &s.alice, PNG).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("upload-") || n.ends_with(".part"))
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with(".png"));
    scan::scan_source(&db, &s.cfg, inbox).await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM inbox_items").await, 3);
    let items = s.get(&items_uri).await;
    assert!(
        items
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["title"] == "Tax letter.pdf")
    );

    let (status, _) = send_bytes(&s.app, &upload_uri, &s.alice, b"MZ not a document").await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let archive_upload = format!(
        "/api/v1/inboxes/{}/uploads",
        archive["id"].as_str().unwrap()
    );
    assert_eq!(
        send_bytes(&s.app, &archive_upload, &s.alice, PDF_A).await.0,
        StatusCode::CONFLICT
    );
    let tiny = assistdms::app(
        db.clone(),
        Config {
            max_file_bytes: 4,
            ..s.cfg.clone()
        },
    );
    assert_eq!(
        send_bytes(&tiny, &upload_uri, &s.alice, PDF_A).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let leftovers = fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".upload-")
        })
        .count();
    assert_eq!(leftovers, 0, "rejected uploads leave no files behind");
    fs::remove_dir_all(&s.root).unwrap();
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn expired_leases_are_reclaimed_and_stale_workers_fenced(db: PgPool) {
    let short = Duration::from_millis(200);
    let id = jobs::enqueue(&db, "test", "k", json!({})).await.unwrap();
    assert_eq!(
        jobs::enqueue(&db, "test", "k", json!({})).await.unwrap(),
        id,
        "one live job per key"
    );

    let crashed = jobs::claim(&db, &["test"], short).await.unwrap().unwrap();
    assert!(
        jobs::claim(&db, &["test"], short).await.unwrap().is_none(),
        "leased"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let retry = jobs::claim(&db, &["test"], Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((retry.id, retry.attempts), (id, 2));

    assert!(!jobs::heartbeat(&db, &crashed, short).await.unwrap());
    assert!(
        !jobs::complete(&db, &crashed).await.unwrap(),
        "stale worker cannot complete"
    );
    assert!(jobs::complete(&db, &retry).await.unwrap());
    assert_eq!(
        count(&db, "SELECT count(*) FROM jobs WHERE state = 'succeeded'").await,
        1
    );

    // A finished key can be enqueued again; failures back off before the next attempt.
    let next = jobs::enqueue(&db, "test", "k", json!({})).await.unwrap();
    assert_ne!(next, id);
    let job = jobs::claim(&db, &["test"], short).await.unwrap().unwrap();
    assert!(jobs::fail(&db, &job, "boom").await.unwrap());
    assert!(
        jobs::claim(&db, &["test"], short).await.unwrap().is_none(),
        "backing off"
    );
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn sources_are_picked_as_one_path_inside_a_mount(db: PgPool) {
    let s = setup(&db).await;
    fs::create_dir_all(s.root.join(".hidden")).unwrap();
    // A link leading out of the mount.
    std::os::unix::fs::symlink(std::env::temp_dir(), s.root.join("link")).unwrap();
    fs::write(s.root.join("file.pdf"), PDF_A).unwrap();
    let folders = |path: &str| format!("/api/v1/folders?library_id={}&path={path}", s.library);

    assert_eq!(s.get(&folders("")).await["folders"], json!(["nas"]));
    // Folders only: no files, hidden entries or links.
    assert_eq!(
        s.get(&folders("nas")).await["folders"],
        json!(["archive", "inbox"])
    );
    assert_eq!(
        s.get(&folders("nas/archive")).await["folders"],
        json!(["sub"])
    );
    for bad in ["nas/../..", "nas/link", "elsewhere", "nas/missing"] {
        let (status, _) = call(&s.app, "GET", &folders(bad), Some(&s.alice), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }

    let add = |path: &str| {
        let body = json!({ "library_id": s.library, "kind": "inbox", "path": path });
        let (app, alice) = (s.app.clone(), s.alice.clone());
        async move { call(&app, "POST", "/api/v1/sources", Some(&alice), Some(body)).await }
    };
    assert_eq!(add("nas/missing").await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        add("elsewhere/inbox").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, _) = add("/nas/inbox/").await;
    assert_eq!(status, StatusCode::CREATED);
    let sources = s.get("/api/v1/sources").await;
    assert_eq!(
        (
            &sources[0]["name"],
            &sources[0]["mount"],
            &sources[0]["path"]
        ),
        (&json!("inbox"), &json!("nas"), &json!("inbox"))
    );

    // Only library admins can browse.
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let bob = login(&s.app, "bob").await;
    let (status, _) = call(&s.app, "GET", &folders("nas"), Some(&bob), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    fs::remove_dir_all(&s.root).unwrap();
}
