//! Review-only filing against real files and PostgreSQL (SPEC.md §5.5–5.8, AC-29, AC-30,
//! AC-32–AC-35): proposals from rules and typed facts, approval binding, the executor's
//! safety checks, crash recovery from the journal, and undo.

mod common;

use std::{fs, os::unix::fs::symlink, path::PathBuf};

use assistdms::{filing, jobs};
use axum::http::StatusCode;
use common::{FIXTURES, PW, Setup, call, login, raw, setup};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

const RULE: &str =
    "Finances/Invoices/{year}/{issuer}/{date} - {issuer} - {document_type} - {invoice_number}";
const TARGET: &str = "Finances/Invoices/2025/Acme Fuel Ltd/2025-02-12 - Acme Fuel Ltd. - Invoice - INV-2025-0042.pdf";

struct Inbox {
    s: Setup,
    inbox: String,
    archive: String,
}

/// Alice's library with an empty archive and an inbox holding `files`, scanned and extracted.
async fn inbox_with(db: &PgPool, files: &[&str]) -> Inbox {
    let s = setup(db, &[], |_| {}).await;
    fs::create_dir_all(s.root.join("inbox")).unwrap();
    for f in files {
        fs::copy(format!("{FIXTURES}/{f}"), s.root.join("inbox").join(f)).unwrap();
    }
    let body = json!({ "library_id": s.library, "name": "Inbox", "kind": "inbox", "mount": "nas", "path": "inbox" });
    let (status, inbox) = call(
        &s.app,
        "POST",
        "/api/v1/sources",
        Some(&s.alice),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{inbox}");
    s.work().await;
    let sources = s.get("/api/v1/sources").await;
    let archive = sources
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "archive")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    Inbox {
        inbox: inbox["id"].as_str().unwrap().to_owned(),
        archive,
        s,
    }
}

impl Inbox {
    async fn propose(&self) {
        filing::maintain(&self.s.db, &self.s.cfg).await.unwrap();
    }

    async fn item(&self, file: &str) -> Value {
        let items = self
            .s
            .get(&format!("/api/v1/inboxes/{}/items", self.inbox))
            .await;
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["rel_path"] == file)
            .unwrap_or_else(|| panic!("no {file} in {items}"))
            .clone()
    }

    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        call(&self.s.app, "POST", uri, Some(&self.s.alice), Some(body)).await
    }

    async fn decide(&self, item: &Value, decision: &str) -> (StatusCode, Value) {
        let p = &item["proposal"];
        let uri = format!(
            "/api/v1/filing-proposals/{}/decision",
            p["id"].as_str().unwrap()
        );
        self.post(
            &uri,
            json!({ "decision": decision, "version": p["version"] }),
        )
        .await
    }

    async fn doc_uri(&self, file: &str) -> String {
        let doc = self.item(file).await["document_id"]
            .as_str()
            .unwrap()
            .to_owned();
        format!("/api/v1/documents/{doc}")
    }

    /// Sets type and date like a reviewer would.
    async fn meta(&self, file: &str, date: &str) {
        let uri = self.doc_uri(file).await;
        let detail = self.s.get(&uri).await;
        let edit = json!({ "title": detail["title"], "doc_type": "invoice", "document_date": date, "tags": [], "notes": null });
        let etag = format!("\"{}\"", detail["version"]);
        let (status, _, body) = raw(
            &self.s.app,
            "PATCH",
            &uri,
            &self.s.alice,
            Some(edit),
            &[("if-match", &etag)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    }

    /// Enters issuer and invoice number, correcting earlier values.
    async fn facts(&self, file: &str, issuer: &str) {
        let uri = self.doc_uri(file).await;
        let detail = self.s.get(&uri).await;
        for (field, value) in [("issuer", issuer), ("invoice_number", "INV-2025/0042")] {
            let old = detail["facts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["field"] == field && f["review_status"] == "confirmed")
                .map(|f| f["id"].clone());
            let body = json!({ "field": field, "value": value, "replaces": old });
            let (status, _) = self.post(&format!("{uri}/facts"), body).await;
            assert_eq!(status, StatusCode::CREATED);
        }
    }

    async fn describe_invoice(&self, file: &str, date: &str, issuer: &str) {
        self.meta(file, date).await;
        self.facts(file, issuer).await;
    }

    async fn add_rule(&self, template: &str) -> String {
        let body = json!({ "library_id": self.s.library, "name": "Invoices", "doc_type": "invoice",
            "dest_source_id": self.archive, "template": template });
        let (status, rule) = self.post("/api/v1/filing-rules", body).await;
        assert_eq!(status, StatusCode::CREATED, "{rule}");
        rule["id"].as_str().unwrap().to_owned()
    }

    async fn file(&self) {
        while jobs::filer_once(&self.s.db, &self.s.cfg).await.unwrap() {}
    }

    fn inbox_path(&self, file: &str) -> PathBuf {
        self.s.root.join("inbox").join(file)
    }

    fn archive_path(&self, rel: &str) -> PathBuf {
        self.s.root.join("archive").join(rel)
    }

    async fn phase(&self, op: &str) -> (String, Option<String>) {
        sqlx::query_as("SELECT phase, error FROM filing_operations WHERE id = $1::uuid")
            .bind(op)
            .fetch_one(&self.s.db)
            .await
            .unwrap()
    }
}

fn sha(path: &PathBuf) -> Vec<u8> {
    Sha256::digest(fs::read(path).unwrap()).to_vec()
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn proposals_wait_for_approval_and_filing_keeps_identity(db: PgPool) {
    let t = inbox_with(&db, &["digital.pdf", "scanned.pdf"]).await;
    t.propose().await;
    let item = t.item("digital.pdf").await;
    assert_eq!(item["state"], "awaiting_review");
    assert!(
        item["proposal"]["blockers"][0]
            .as_str()
            .unwrap()
            .contains("no filing rule")
    );

    // AC-29: missing facts block; once described, the path is portable and deterministic.
    t.add_rule(RULE).await;
    t.meta("digital.pdf", "2025-02-12").await;
    t.propose().await;
    let blockers = t.item("digital.pdf").await["proposal"]["blockers"].clone();
    assert_eq!(
        blockers,
        json!(["missing issuer", "missing invoice_number"])
    );
    t.facts("digital.pdf", "Acme Fuel Ltd.").await;
    t.propose().await;
    let item = t.item("digital.pdf").await;
    assert_eq!(item["proposal"]["path"], TARGET, "{item}");
    assert_eq!(item["proposal"]["blockers"], json!([]));
    let original = sha(&t.inbox_path("digital.pdf"));
    let doc = item["document_id"].clone();

    // AC-30: nothing moves before approval; viewers cannot approve; stale versions fail.
    t.file().await;
    assert!(t.inbox_path("digital.pdf").exists() && !t.archive_path(TARGET).exists());
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let (status, _) = call(
        &t.s.app,
        "PUT",
        &format!("/api/v1/libraries/{}/members/bob", t.s.library),
        Some(&t.s.alice),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let bob = login(&t.s.app, "bob").await;
    let uri = format!(
        "/api/v1/filing-proposals/{}/decision",
        item["proposal"]["id"].as_str().unwrap()
    );
    let body = json!({ "decision": "approve", "version": item["proposal"]["version"] });
    assert_eq!(
        call(&t.s.app, "POST", &uri, Some(&bob), Some(body)).await.0,
        StatusCode::FORBIDDEN
    );
    let stale = json!({ "decision": "approve", "version": 0 });
    assert_eq!(t.post(&uri, stale).await.0, StatusCode::CONFLICT);

    // A metadata change after the proposal was shown invalidates the approval.
    t.describe_invoice("digital.pdf", "2025-03-01", "Acme Fuel Ltd.")
        .await;
    let (status, _) = t.decide(&item, "approve").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let item = t.item("digital.pdf").await;
    assert!(
        item["proposal"]["path"]
            .as_str()
            .unwrap()
            .contains("2025-03-01")
    );

    // A paused inbox blocks approval.
    let pause = |paused: bool| {
        let uri = format!("/api/v1/inboxes/{}", t.inbox);
        let app = t.s.app.clone();
        let alice = t.s.alice.clone();
        async move {
            call(
                &app,
                "PATCH",
                &uri,
                Some(&alice),
                Some(json!({ "filing_paused": paused })),
            )
            .await
            .0
        }
    };
    assert_eq!(pause(true).await, StatusCode::NO_CONTENT);
    assert_eq!(t.decide(&item, "approve").await.0, StatusCode::CONFLICT);
    assert_eq!(pause(false).await, StatusCode::NO_CONTENT);

    // The worker never moves files; the filer does, after approval.
    let (status, op) = t.decide(&item, "approve").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{op}");
    let s = &t.s;
    let remove = |id: String| async move {
        let uri = format!("/api/v1/sources/{id}");
        call(&s.app, "DELETE", &uri, Some(&s.alice), None).await
    };
    // A source cannot be removed while a move into or out of it is pending.
    assert_eq!(remove(t.archive.clone()).await.0, StatusCode::CONFLICT);
    t.s.work().await;
    assert!(t.inbox_path("digital.pdf").exists());
    t.file().await;
    let target = "Finances/Invoices/2025/Acme Fuel Ltd/2025-03-01 - Acme Fuel Ltd. - Invoice - INV-2025-0042.pdf";
    assert!(!t.inbox_path("digital.pdf").exists());
    assert_eq!(
        sha(&t.archive_path(target)),
        original,
        "AC-32: bytes preserved"
    );
    assert_eq!(
        t.phase(op["operation_id"].as_str().unwrap()).await.0,
        "completed"
    );

    // Same document and revision, still searchable, with the new location.
    let detail =
        t.s.get(&format!("/api/v1/documents/{}", doc.as_str().unwrap()))
            .await;
    let states: Vec<(String, String)> = detail["locations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["rel_path"].as_str().unwrap().to_owned(),
                l["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        states.contains(&(target.to_owned(), "available".into())),
        "{states:?}"
    );
    assert!(
        states.contains(&("digital.pdf".to_owned(), "moved".into())),
        "{states:?}"
    );
    let hits = t.s.search(&t.s.alice, "INV 2025 0042").await;
    assert_eq!(hits[0]["document_id"], doc);
    assert_eq!(t.item("digital.pdf").await["state"], "filed");

    // Rescanning both sources finds nothing new and nothing missing.
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM document_revisions")
        .fetch_one(&db)
        .await
        .unwrap();
    for source in [&t.inbox, &t.archive] {
        assistdms::scan::scan_source(&db, &t.s.cfg, source.parse().unwrap())
            .await
            .unwrap();
    }
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM document_revisions")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(before, after);

    // A rejected item stays in the inbox without new proposals (AC-28).
    let rx = t.item("scanned.pdf").await;
    assert_eq!(t.decide(&rx, "reject").await.0, StatusCode::OK);
    t.propose().await;
    let rx2 = t.item("scanned.pdf").await;
    assert_eq!(
        (rx2["state"].as_str(), &rx2["proposal"]["version"]),
        (Some("rejected"), &rx["proposal"]["version"])
    );
    assert!(t.inbox_path("scanned.pdf").exists());

    let history = t.s.get("/api/v1/filing-operations").await;
    assert_eq!(history[0]["can_undo"], true);
    assert_eq!(history[0]["to_path"], target);

    // Removing both sources unregisters them, their documents and filing history, and leaves
    // every file where it is.
    let docs = t.s.get("/api/v1/documents").await.as_array().unwrap().len() as u64;
    let (status, body) = remove(t.archive.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = remove(t.inbox.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["documents_removed"], docs,
        "the moved document went with the inbox"
    );
    assert_eq!(t.s.get("/api/v1/sources").await, json!([]));
    assert_eq!(t.s.get("/api/v1/documents").await, json!([]));
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM filing_operations) + (SELECT count(*) FROM filing_rules) \
           + (SELECT count(*) FROM document_revisions)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(left, 0);
    assert!(t.archive_path(target).exists() && t.inbox_path("scanned.pdf").exists());
    assert_eq!(remove(t.inbox.clone()).await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn unsafe_targets_and_changed_conditions_never_write(db: PgPool) {
    let t = inbox_with(&db, &["digital.pdf"]).await;
    t.add_rule(RULE).await;

    // AC-34: a malicious value cannot add folders or escape.
    t.describe_invoice("digital.pdf", "2025-02-12", "../../etc/passwd")
        .await;
    t.propose().await;
    let item = t.item("digital.pdf").await;
    let path = item["proposal"]["path"].as_str().unwrap();
    assert_eq!(path.split('/').count(), 5, "{path}");
    assert!(
        path.starts_with("Finances/Invoices/2025/-..-etc-passwd/"),
        "{path}"
    );
    assert!(
        item["proposal"]["notes"]
            .to_string()
            .contains("path characters")
    );
    t.describe_invoice("digital.pdf", "2025-02-12", "Acme Fuel Ltd.")
        .await;
    t.propose().await;

    // A rule cannot target another library's source, or an inbox.
    let (_, other) = t
        .post("/api/v1/libraries", json!({ "name": "Other" }))
        .await;
    fs::create_dir_all(t.s.root.join("other")).unwrap();
    let (_, foreign) = t.post("/api/v1/sources", json!({ "library_id": other["id"], "name": "O", "kind": "archive", "mount": "nas", "path": "other" })).await;
    for dest in [foreign["id"].as_str().unwrap(), t.inbox.as_str()] {
        let body = json!({ "library_id": t.s.library, "name": "x", "dest_source_id": dest, "template": "{title}" });
        assert_eq!(
            t.post("/api/v1/filing-rules", body).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let bad = json!({ "library_id": t.s.library, "name": "x", "dest_source_id": t.archive, "template": "../{title}" });
    assert_eq!(
        t.post("/api/v1/filing-rules", bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // An external file appearing at the target after approval is never overwritten.
    let item = t.item("digital.pdf").await;
    let (_, op) = t.decide(&item, "approve").await;
    let op = op["operation_id"].as_str().unwrap().to_owned();
    fs::create_dir_all(t.archive_path(TARGET).parent().unwrap()).unwrap();
    fs::write(t.archive_path(TARGET), b"someone else's file").unwrap();
    t.file().await;
    let (phase, error) = t.phase(&op).await;
    assert_eq!(phase, "failed");
    assert!(error.unwrap().contains("exists"));
    assert_eq!(
        fs::read(t.archive_path(TARGET)).unwrap(),
        b"someone else's file"
    );
    assert!(t.inbox_path("digital.pdf").exists());
    fs::remove_file(t.archive_path(TARGET)).unwrap();

    // The approver losing access before execution stops it.
    let regen = format!(
        "/api/v1/inbox-items/{}/proposals",
        item["id"].as_str().unwrap()
    );
    assert_eq!(t.post(&regen, json!({})).await.0, StatusCode::OK);
    let item = t.item("digital.pdf").await;
    let (_, op) = t.decide(&item, "approve").await;
    let op = op["operation_id"].as_str().unwrap().to_owned();
    assistdms::create_user(&db, "carol", PW, true)
        .await
        .unwrap();
    let lib = format!("/api/v1/libraries/{}/members", t.s.library);
    call(
        &t.s.app,
        "PUT",
        &format!("{lib}/carol"),
        Some(&t.s.alice),
        Some(json!({ "role": "admin" })),
    )
    .await;
    let carol = login(&t.s.app, "carol").await;
    let (status, _) = call(
        &t.s.app,
        "PUT",
        &format!("{lib}/alice"),
        Some(&carol),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    t.file().await;
    assert_eq!(t.phase(&op).await.0, "failed");
    assert!(t.inbox_path("digital.pdf").exists() && !t.archive_path(TARGET).exists());
    call(
        &t.s.app,
        "PUT",
        &format!("{lib}/alice"),
        Some(&carol),
        Some(json!({ "role": "admin" })),
    )
    .await;

    // Source bytes changing after approval: nothing is moved, the inbox file stays.
    assert_eq!(t.post(&regen, json!({})).await.0, StatusCode::OK);
    let item = t.item("digital.pdf").await;
    let (_, op) = t.decide(&item, "approve").await;
    let op = op["operation_id"].as_str().unwrap().to_owned();
    let mut bytes = fs::read(t.inbox_path("digital.pdf")).unwrap();
    bytes.extend_from_slice(b"\n% appended");
    fs::write(t.inbox_path("digital.pdf"), &bytes).unwrap();
    t.file().await;
    let (phase, error) = t.phase(&op).await;
    assert_eq!(phase, "failed", "{error:?}");
    assert_eq!(fs::read(t.inbox_path("digital.pdf")).unwrap(), bytes);
    assert!(!t.archive_path(TARGET).exists());

    // A symlinked destination folder is refused when proposing and when executing.
    let outside = t.s.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::remove_dir_all(t.archive_path("Finances")).unwrap();
    symlink(&outside, t.archive_path("Finances")).unwrap();
    // The changed bytes are a new revision and a new inbox item; it gets its own proposal.
    assistdms::scan::scan_source(&db, &t.s.cfg, t.inbox.parse().unwrap())
        .await
        .unwrap();
    t.s.work().await;
    t.propose().await;
    let item = t.item("digital.pdf").await;
    assert!(
        item["proposal"]["blockers"]
            .to_string()
            .contains("file or link"),
        "{item}"
    );
    let uri = format!(
        "/api/v1/filing-proposals/{}",
        item["proposal"]["id"].as_str().unwrap()
    );
    let body = json!({ "version": item["proposal"]["version"], "dest_source_id": t.archive, "path": "Finances/x.pdf" });
    let (status, edited) = call(&t.s.app, "PATCH", &uri, Some(&t.s.alice), Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{edited}");
    assert!(
        edited["blockers"].to_string().contains("file or link"),
        "{edited}"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn interrupted_operations_resume_from_the_journal(db: PgPool) {
    let t = inbox_with(&db, &["digital.pdf", "scanned.pdf", "note.png"]).await;
    let body = json!({ "library_id": t.s.library, "name": "Everything", "dest_source_id": t.archive, "template": "Filed/{original_name}" });
    assert_eq!(
        t.post("/api/v1/filing-rules", body).await.0,
        StatusCode::CREATED
    );
    t.propose().await;
    let mut ops = Vec::new();
    for file in ["digital.pdf", "scanned.pdf", "note.png"] {
        let (status, op) = t.decide(&t.item(file).await, "approve").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{op}");
        ops.push(op["operation_id"].as_str().unwrap().to_owned());
    }
    let journal = |op: &str, phase: &'static str, stat: Option<assistdms::scan::FileStat>| {
        let (db, op) = (db.clone(), op.to_owned());
        async move {
            sqlx::query(
                "UPDATE filing_operations SET phase = $2, from_mtime_ns = coalesce($3, from_mtime_ns), \
                   from_inode = coalesce($4, from_inode) WHERE id = $1::uuid",
            )
            .bind(op)
            .bind(phase)
            .bind(stat.map(|s| s.mtime_ns))
            .bind(stat.map(|s| s.inode))
            .execute(&db)
            .await
            .unwrap();
        }
    };
    let paths = |file: &str, op: &str| {
        let target = t.archive_path(&format!("Filed/{file}"));
        let temp = target.with_file_name(format!(".assistdms-{op}.part"));
        (target, temp)
    };
    let stat = |p: &PathBuf| assistdms::scan::FileStat::of(&fs::metadata(p).unwrap());
    fs::create_dir_all(t.archive_path("Filed")).unwrap();

    // Crash while copying: the half-written temp file is discarded and the copy redone.
    let (target, temp) = paths("digital.pdf", &ops[0]);
    let original = sha(&t.inbox_path("digital.pdf"));
    fs::write(&temp, b"half a pdf").unwrap();
    journal(&ops[0], "copying", None).await;
    filing::run_operation(&db, &t.s.cfg, ops[0].parse().unwrap())
        .await
        .unwrap();
    assert_eq!(t.phase(&ops[0]).await.0, "completed");
    assert_eq!(sha(&target), original);
    assert!(!temp.exists() && !t.inbox_path("digital.pdf").exists());

    // Crash right after link() but before the journal said so: target and temp are one file,
    // so the move is finished, not repeated or reported as a collision.
    let (target, temp) = paths("scanned.pdf", &ops[1]);
    fs::copy(t.inbox_path("scanned.pdf"), &temp).unwrap();
    fs::hard_link(&temp, &target).unwrap();
    journal(
        &ops[1],
        "verified",
        Some(stat(&t.inbox_path("scanned.pdf"))),
    )
    .await;
    filing::run_operation(&db, &t.s.cfg, ops[1].parse().unwrap())
        .await
        .unwrap();
    assert_eq!(t.phase(&ops[1]).await.0, "completed");
    assert!(!temp.exists() && target.exists() && !t.inbox_path("scanned.pdf").exists());

    // After publication the journal must agree with the filesystem: a changed filed copy
    // stops for reconciliation, and the original is never removed.
    let (target, _) = paths("note.png", &ops[2]);
    fs::write(&target, b"changed after filing").unwrap();
    journal(&ops[2], "published", Some(stat(&t.inbox_path("note.png")))).await;
    filing::run_operation(&db, &t.s.cfg, ops[2].parse().unwrap())
        .await
        .unwrap();
    let (phase, error) = t.phase(&ops[2]).await;
    assert_eq!(phase, "needs_reconciliation", "{error:?}");
    assert!(t.inbox_path("note.png").exists());

    // An original that changed after copying is kept next to the filed copy.
    fs::copy(t.inbox_path("note.png"), &target).unwrap();
    journal(
        &ops[2],
        "published",
        Some(assistdms::scan::FileStat {
            size: 0,
            mtime_ns: 0,
            inode: 0,
        }),
    )
    .await;
    filing::run_operation(&db, &t.s.cfg, ops[2].parse().unwrap())
        .await
        .unwrap();
    assert_eq!(t.phase(&ops[2]).await.0, "source_cleanup_pending");
    assert!(t.inbox_path("note.png").exists() && target.exists());
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn undo_returns_unchanged_files_only(db: PgPool) {
    let t = inbox_with(&db, &["digital.pdf"]).await;
    t.add_rule(RULE).await;
    t.describe_invoice("digital.pdf", "2025-02-12", "Acme Fuel Ltd.")
        .await;
    t.propose().await;
    let (_, op) = t.decide(&t.item("digital.pdf").await, "approve").await;
    let op = op["operation_id"].as_str().unwrap().to_owned();
    t.file().await;
    let original = sha(&t.archive_path(TARGET));

    // Original inbox path occupied: the undo fails and overwrites nothing.
    fs::write(t.inbox_path("digital.pdf"), b"new scan with the same name").unwrap();
    let (status, undo) = t
        .post(&format!("/api/v1/filing-operations/{op}/undo"), json!({}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{undo}");
    t.file().await;
    let undo = undo["operation_id"].as_str().unwrap().to_owned();
    assert_eq!(t.phase(&undo).await.0, "failed");
    assert_eq!(
        fs::read(t.inbox_path("digital.pdf")).unwrap(),
        b"new scan with the same name"
    );
    assert_eq!(sha(&t.archive_path(TARGET)), original);
    fs::remove_file(t.inbox_path("digital.pdf")).unwrap();

    // Free path and unchanged file: the file goes back, for review only (AC-35).
    let (status, undo) = t
        .post(&format!("/api/v1/filing-operations/{op}/undo"), json!({}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    t.file().await;
    assert_eq!(
        t.phase(undo["operation_id"].as_str().unwrap()).await.0,
        "completed"
    );
    assert_eq!(sha(&t.inbox_path("digital.pdf")), original);
    assert!(!t.archive_path(TARGET).exists());
    let item = t.item("digital.pdf").await;
    assert_eq!(item["state"], "awaiting_review");
    assert_eq!(
        t.post(&format!("/api/v1/filing-operations/{op}/undo"), json!({}))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE action LIKE 'filing.%' ORDER BY occurred_at",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    for a in [
        "filing.approve",
        "filing.completed",
        "filing.undo",
        "filing.failed",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a} in {actions:?}");
    }

    // Filed again, then changed in the archive: undo refuses and leaves it alone.
    t.propose().await;
    let (_, op) = t.decide(&t.item("digital.pdf").await, "approve").await;
    let op = op["operation_id"].as_str().unwrap().to_owned();
    t.file().await;
    assert_eq!(t.phase(&op).await.0, "completed");
    fs::write(t.archive_path(TARGET), b"annotated").unwrap();
    let (_, undo) = t
        .post(&format!("/api/v1/filing-operations/{op}/undo"), json!({}))
        .await;
    t.file().await;
    assert_eq!(
        t.phase(undo["operation_id"].as_str().unwrap()).await.0,
        "failed"
    );
    assert_eq!(fs::read(t.archive_path(TARGET)).unwrap(), b"annotated");
    assert!(!t.inbox_path("digital.pdf").exists());
}
