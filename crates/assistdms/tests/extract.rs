//! Extraction, OCR, search, viewer endpoints and metadata edits against real files, Poppler,
//! Tesseract and PostgreSQL (SPEC.md AC-01, AC-04, AC-05, AC-06). Needs poppler-utils,
//! tesseract-ocr (English) and libtiff-tools on PATH.

mod common;

use std::{fs, path::PathBuf, time::Duration};

use assistdms::{Config, jobs};
use axum::{Router, http::StatusCode};
use common::{PW, Session, call, login, raw};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

struct Setup {
    db: PgPool,
    app: Router,
    cfg: Config,
    root: PathBuf,
    alice: Session,
    library: String,
}

/// Alice's library with an archive source holding `files` from the fixtures, scanned.
async fn setup(db: &PgPool, files: &[&str], tweak: impl FnOnce(&mut Config)) -> Setup {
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
    async fn work(&self) {
        while jobs::work_once(&self.db, &self.cfg).await.unwrap() {}
    }

    async fn get(&self, uri: &str) -> Value {
        let (status, body) = call(&self.app, "GET", uri, Some(&self.alice), None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    }

    async fn search(&self, session: &Session, query: &str) -> Vec<Value> {
        let body = json!({ "query": query });
        let (status, res) = call(
            &self.app,
            "POST",
            "/api/v1/search",
            Some(session),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{res}");
        res["results"].as_array().unwrap().clone()
    }

    /// Document id by title (the file name for scanned files).
    async fn doc(&self, title: &str) -> String {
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

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn every_supported_format_becomes_searchable_page_text(db: PgPool) {
    let files = [
        "digital.pdf",
        "scanned.pdf",
        "mixed.pdf",
        "photo.jpg",
        "note.png",
        "fax.tif",
    ];
    let s = setup(&db, &files, |_| {}).await;
    s.work().await;

    // AC-01: every format is processed, with the right number of pages.
    let docs = s.get("/api/v1/documents").await;
    assert_eq!(docs.as_array().unwrap().len(), files.len());
    for doc in docs.as_array().unwrap() {
        assert_eq!(doc["extraction_status"], "done", "{doc}");
        let pages = if ["mixed.pdf", "fax.tif"].contains(&doc["title"].as_str().unwrap()) {
            2
        } else {
            1
        };
        assert_eq!(doc["page_count"], pages, "{doc}");
    }

    // AC-01, AC-06: text from native, OCR and mixed pages leads to the right document and page;
    // identifiers match whatever punctuation the query uses.
    for (query, title, page) in [
        ("INV-2025/0042", "digital.pdf", 1),
        ("inv 2025 0042", "digital.pdf", 1),
        ("INV20250042", "digital.pdf", 1),
        ("amoxicillin", "scanned.pdf", 1),
        ("meter number", "mixed.pdf", 1),
        ("water bill", "mixed.pdf", 2),
        ("99812", "photo.jpg", 1),
        ("passport", "note.png", 1),
        ("renewal notice", "fax.tif", 2),
    ] {
        let hits = s.search(&s.alice, query).await;
        assert!(!hits.is_empty(), "no hit for {query}");
        assert_eq!(
            (
                hits[0]["title"].as_str().unwrap(),
                hits[0]["page"].as_i64().unwrap()
            ),
            (title, page),
            "{query}: {hits:?}"
        );
    }
    let hits = s.search(&s.alice, "inv 2025 0042").await;
    assert_eq!(hits[0]["exact"], true);
    let hits = s.search(&s.alice, "amoxicillin").await;
    assert!(
        hits[0]["snippet"]
            .as_str()
            .unwrap()
            .contains("\u{E000}Amoxicillin\u{E001}"),
        "{hits:?}"
    );

    // Page text records how it was obtained.
    let scanned = s.doc("scanned.pdf").await;
    let detail = s.get(&format!("/api/v1/documents/{scanned}")).await;
    let revision = detail["revision_id"].as_str().unwrap();
    let page = s
        .get(&format!(
            "/api/v1/documents/{scanned}/revisions/{revision}/pages/1"
        ))
        .await;
    assert_eq!(page["method"], "ocr");
    assert!(page["ocr_confidence"].as_f64().unwrap() > 50.0, "{page}");
    assert_eq!(detail["available"], true);
    assert_eq!(detail["locations"][0]["rel_path"], "scanned.pdf");

    // Previews for PDF and TIFF pages; originals download unchanged, images may show inline.
    let fax = s.doc("fax.tif").await;
    let detail = s.get(&format!("/api/v1/documents/{fax}")).await;
    let revision = detail["revision_id"].as_str().unwrap();
    let uri = format!("/api/v1/documents/{fax}/revisions/{revision}/pages/2/preview");
    let (status, headers, body) = raw(&s.app, "GET", &uri, &s.alice, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/jpeg");
    assert!(body.starts_with(&[0xFF, 0xD8]));

    let digital = s.doc("digital.pdf").await;
    let detail = s.get(&format!("/api/v1/documents/{digital}")).await;
    let revision = detail["revision_id"].as_str().unwrap();
    let uri = format!("/api/v1/documents/{digital}/revisions/{revision}/original?inline=true");
    let (status, headers, body) = raw(&s.app, "GET", &uri, &s.alice, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, fs::read(format!("{FIXTURES}/digital.pdf")).unwrap());
    assert_eq!(
        headers["content-disposition"], "attachment; filename=\"digital.pdf\"",
        "PDFs never inline"
    );
    assert_eq!(headers["content-security-policy"], "sandbox");
    let photo = s.doc("photo.jpg").await;
    let detail = s.get(&format!("/api/v1/documents/{photo}")).await;
    let revision = detail["revision_id"].as_str().unwrap();
    let uri = format!("/api/v1/documents/{photo}/revisions/{revision}/original?inline=true");
    let (status, headers, _) = raw(&s.app, "GET", &uri, &s.alice, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-disposition"], "inline");

    // Search, detail, previews and originals are library scoped.
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let bob = login(&s.app, "bob").await;
    assert!(s.search(&bob, "amoxicillin").await.is_empty());
    let other = json!({ "query": "amoxicillin", "library_ids": [s.library] });
    let (_, res) = call(&s.app, "POST", "/api/v1/search", Some(&bob), Some(other)).await;
    assert_eq!(
        res["results"],
        json!([]),
        "naming a library does not grant access"
    );
    let (status, _) = call(
        &s.app,
        "GET",
        &format!("/api/v1/documents/{photo}"),
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = raw(&s.app, "GET", &uri, &bob, None, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn broken_documents_fail_safely_and_others_continue(db: PgPool) {
    let files = ["broken.pdf", "locked.pdf", "mixed.pdf", "digital.pdf"];
    let s = setup(&db, &files, |cfg| cfg.max_pages = 1).await;
    s.work().await;

    // AC-04: each failure is recorded with its reason; the good document is unaffected.
    for (title, status, failure) in [
        ("broken.pdf", "failed", Some("corrupt")),
        ("locked.pdf", "failed", Some("password")),
        ("mixed.pdf", "failed", Some("oversize")),
        ("digital.pdf", "done", None),
    ] {
        let id = s.doc(title).await;
        let detail = s.get(&format!("/api/v1/documents/{id}")).await;
        assert_eq!(detail["extraction_status"], status, "{title}: {detail}");
        assert_eq!(
            detail["extraction_failure"],
            json!(failure),
            "{title}: {detail}"
        );
        if failure.is_some() {
            assert!(
                detail["extraction_message"]
                    .as_str()
                    .is_some_and(|m| !m.is_empty())
            );
        }
    }
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE state IN ('queued', 'running', 'retry_wait', 'failed')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(live, 0, "file problems are recorded, not retried");
    assert!(s.search(&s.alice, "INV-2025/0042").await.len() == 1);

    // A vanished original fails reprocessing as missing and cannot be downloaded.
    let digital = s.doc("digital.pdf").await;
    let revision = s.get(&format!("/api/v1/documents/{digital}")).await["revision_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::remove_file(s.root.join("archive/digital.pdf")).unwrap();
    let uri = format!("/api/v1/documents/{digital}/reprocess");
    let (status, _) = call(&s.app, "POST", &uri, Some(&s.alice), None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    s.work().await;
    let detail = s.get(&format!("/api/v1/documents/{digital}")).await;
    assert_eq!(detail["extraction_failure"], "missing", "{detail}");
    let uri = format!("/api/v1/documents/{digital}/revisions/{revision}/original");
    assert_eq!(
        raw(&s.app, "GET", &uri, &s.alice, None, &[]).await.0,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn metadata_edits_need_the_current_version_and_an_editor(db: PgPool) {
    let s = setup(&db, &["digital.pdf"], |_| {}).await;
    s.work().await;
    let id = s.doc("digital.pdf").await;
    let uri = format!("/api/v1/documents/{id}");
    let (_, headers, _) = raw(&s.app, "GET", &uri, &s.alice, None, &[]).await;
    assert_eq!(headers["etag"], "\"1\"");
    let edit = json!({
        "title": "Boiler service", "document_date": "2025-03-01", "doc_type": "invoice",
        "tags": ["energy", "home", "energy"], "notes": "Paid by transfer",
    });

    let (status, _, _) = raw(&s.app, "PATCH", &uri, &s.alice, Some(edit.clone()), &[]).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    let (status, headers, body) = raw(
        &s.app,
        "PATCH",
        &uri,
        &s.alice,
        Some(edit.clone()),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["etag"], "\"2\"");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["tags"], json!(["energy", "home"]));
    assert_eq!(body["document_date"], "2025-03-01");
    let (status, _, _) = raw(
        &s.app,
        "PATCH",
        &uri,
        &s.alice,
        Some(edit.clone()),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "stale version");

    // The new title is searchable even though the text never mentions it.
    let hits = s.search(&s.alice, "boiler").await;
    assert_eq!(hits[0]["title"], "Boiler service");

    assistdms::create_user(&db, "carol", PW, false)
        .await
        .unwrap();
    let member = format!("/api/v1/libraries/{}/members/carol", s.library);
    let (status, _) = call(
        &s.app,
        "PUT",
        &member,
        Some(&s.alice),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let carol = login(&s.app, "carol").await;
    let (status, _, _) = raw(
        &s.app,
        "PATCH",
        &uri,
        &carol,
        Some(edit),
        &[("if-match", "\"2\"")],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("{uri}/reprocess"),
        Some(&carol),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action = 'document.update'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(audited, 1);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn a_stale_extraction_worker_cannot_publish(db: PgPool) {
    let s = setup(&db, &["mixed.pdf"], |_| {}).await;
    let scan = jobs::claim(&db, &["scan_source"], Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    jobs::run_one(&db, &s.cfg, scan).await.unwrap();

    // AC-05: a worker loses its lease mid-job; the job is reclaimed and finished elsewhere.
    let stale = jobs::claim(&db, &["extract_revision"], Duration::from_millis(200))
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(jobs::work_once(&db, &s.cfg).await.unwrap());
    jobs::run_one(&db, &s.cfg, stale).await.unwrap();

    let (pages, page_count, status): (i64, i32, String) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM pages), page_count, extraction_status FROM document_revisions",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!((pages, page_count, status.as_str()), (2, 2, "done"));
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state FROM jobs WHERE kind = 'extract_revision'")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(states, ["succeeded"]);
}
