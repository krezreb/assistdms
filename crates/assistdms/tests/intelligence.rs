//! Classification, typed facts, entity mentions and review against a fake Ollama chat model
//! (SPEC.md §5.3, AC-08 plumbing, AC-17). The fake answers like a model would, including
//! mistakes the server must catch: fields of another type, invalid values, quotes that are not
//! in the text, and malformed JSON. Real model quality is measured on a labelled corpus.

mod common;

use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use common::{PW, Setup, call, login, raw, setup};
use serde_json::{Value, json};
use sqlx::PgPool;

fn answer(text: &str) -> Value {
    let field = |name: &str, value: &str, currency: Value, quote: Value| json!({ "name": name, "value": value, "currency": currency, "page": 1, "quote": quote });
    let acme = json!({ "name": "Acme Fuel Ltd.", "kind": "organization", "role": "supplier", "page": 1, "quote": null });
    if text.contains("INV-2025/0042") {
        json!({
            "document_type": "invoice", "title": "Heating oil invoice", "language": "en",
            "document_date": null, "summary": "Invoice for a heating oil delivery.",
            "fields": [
                field("invoice_number", "INV-2025/0042", Value::Null, json!("Invoice INV-2025/0042")),
                field("total", "412.50", json!("EUR"), json!("Total due 412.50 EUR")),
                field("issuer", "Acme Fuel", Value::Null, json!("Acme Fuel Ltd")),
                field("due_date", "2025-13-01", Value::Null, json!("due")),
                field("medication", "Aspirin", Value::Null, json!("Aspirin")),
            ],
            "entities": [acme],
        })
    } else if text.contains("Amoxicillin") {
        json!({
            "document_type": "prescription", "title": "Amoxicillin prescription", "language": "en",
            "document_date": null, "summary": null,
            "fields": [
                field("medication", "Amoxicillin", Value::Null, json!("Amoxicillin")),
                field("strength", "500 mg", Value::Null, json!("Amoxicillin 500 mg")),
                field("directions", "Take three times daily", Value::Null, json!("Take three times daily")),
            ],
            "entities": [{ "name": "Dr Jane Smith", "kind": "person", "role": "prescriber", "page": null, "quote": null }],
        })
    } else if text.contains("Library card") {
        json!("not the requested JSON")
    } else {
        json!({
            "document_type": "other", "title": null, "language": "en", "document_date": null,
            "summary": null, "fields": [], "entities": [acme],
        })
    }
}

async fn fake_ollama() -> String {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                Json(json!({ "models": [{ "name": "fake-chat:latest", "digest": "sha256:ccc" }] }))
            }),
        )
        .route(
            "/api/chat",
            post(|Json(req): Json<Value>| async move {
                // The server must constrain the answer with the JSON schema and keep the document
                // out of the system prompt.
                let types = &req["format"]["properties"]["document_type"]["enum"];
                if !types
                    .as_array()
                    .is_some_and(|t| t.contains(&json!("invoice")))
                    || req["messages"][0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("Page 1")
                {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "bad request" })),
                    );
                }
                let text = req["messages"][1]["content"].as_str().unwrap();
                let content = match answer(text) {
                    Value::String(s) => s,
                    v => v.to_string(),
                };
                (
                    StatusCode::OK,
                    Json(json!({ "message": { "role": "assistant", "content": content } })),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn analyzed(db: &PgPool, files: &[&str]) -> Setup {
    let url = fake_ollama().await;
    let s = setup(db, files, |cfg| {
        cfg.ollama_url = Some(url);
        cfg.chat_model = Some("fake-chat".into());
    })
    .await;
    s.work().await;
    s
}

fn fact<'a>(detail: &'a Value, field: &str) -> Vec<&'a Value> {
    detail["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["field"] == field)
        .collect()
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn analysis_suggests_type_facts_and_entities_with_checked_evidence(db: PgPool) {
    let s = analyzed(
        &db,
        &["digital.pdf", "scanned.pdf", "mixed.pdf", "photo.jpg"],
    )
    .await;

    let invoice = s
        .get(&format!(
            "/api/v1/documents/{}",
            s.doc("Heating oil invoice").await
        ))
        .await;
    assert_eq!(invoice["doc_type"], "invoice");
    assert_eq!(invoice["summary"], "Invoice for a heating oil delivery.");
    assert_eq!(invoice["analysis"]["status"], "complete");
    let number = fact(&invoice, "invoice_number");
    assert_eq!(
        (
            number[0]["value"].as_str(),
            number[0]["evidence_found"].as_bool()
        ),
        (Some("INV-2025/0042"), Some(true))
    );
    assert_eq!(number[0]["review_status"], "suggested");
    let total = fact(&invoice, "total");
    assert_eq!(
        (total[0]["value"].as_str(), total[0]["currency"].as_str()),
        (Some("412.50"), Some("EUR"))
    );
    assert_eq!(
        fact(&invoice, "issuer")[0]["evidence_found"],
        false,
        "quote not in the text"
    );
    assert!(
        fact(&invoice, "due_date").is_empty(),
        "invalid date dropped"
    );
    assert!(
        fact(&invoice, "medication").is_empty(),
        "not an invoice field"
    );

    // OCR text is evidence too.
    let rx = s
        .get(&format!(
            "/api/v1/documents/{}",
            s.doc("Amoxicillin prescription").await
        ))
        .await;
    assert_eq!(rx["doc_type"], "prescription");
    assert_eq!(fact(&rx, "strength")[0]["evidence_found"], true);
    assert_eq!(rx["mentions"][0]["role"], "prescriber");
    assert_eq!(rx["mentions"][0]["evidence_found"], false);

    // A malformed answer is recorded and changes nothing.
    let photo = s
        .get(&format!("/api/v1/documents/{}", s.doc("photo.jpg").await))
        .await;
    assert_eq!(photo["analysis"]["status"], "invalid_output");
    assert_eq!(
        (photo["doc_type"].clone(), photo["facts"].clone()),
        (Value::Null, json!([]))
    );

    // The same supplier in another document is suggested as the same entity, not linked.
    let gas = s
        .get(&format!("/api/v1/documents/{}", s.doc("mixed.pdf").await))
        .await;
    let (a, b) = (&invoice["mentions"][0], &gas["mentions"][0]);
    assert_eq!(a["entity_id"], b["entity_id"]);
    let mut reasons = [
        a["match_reason"].as_str().unwrap(),
        b["match_reason"].as_str().unwrap(),
    ];
    reasons.sort();
    assert_eq!(reasons, ["new entity", "same name as an existing entity"]);
    assert_eq!(
        (a["review_status"].as_str(), b["entity_status"].as_str()),
        (Some("suggested"), Some("provisional"))
    );

    let review = s.get("/api/v1/review").await;
    assert_eq!(review["facts"].as_array().unwrap().len(), 6);
    assert_eq!(review["mentions"].as_array().unwrap().len(), 3);
    let entities = s.get("/api/v1/entities?q=acme").await;
    assert_eq!(
        (
            entities[0]["name"].as_str(),
            entities[0]["documents"].as_i64()
        ),
        (Some("Acme Fuel Ltd."), Some(2))
    );

    // Library scope applies to suggestions and entities.
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let bob = login(&s.app, "bob").await;
    let (_, review) = call(&s.app, "GET", "/api/v1/review", Some(&bob), None).await;
    assert_eq!(review, json!({ "facts": [], "mentions": [] }));
    let (_, entities) = call(&s.app, "GET", "/api/v1/entities", Some(&bob), None).await;
    assert_eq!(entities, json!([]));
    let fact_id = number[0]["id"].as_str().unwrap();
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/api/v1/facts/{fact_id}/review"),
        Some(&bob),
        Some(json!({ "decision": "confirm" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn user_decisions_survive_reanalysis(db: PgPool) {
    let s = analyzed(&db, &["digital.pdf", "mixed.pdf"]).await;
    let invoice_id = s.doc("Heating oil invoice").await;
    let uri = format!("/api/v1/documents/{invoice_id}");
    let invoice = s.get(&uri).await;
    let id_of = |field: &str| fact(&invoice, field)[0]["id"].as_str().unwrap().to_owned();
    let post = |uri: String, body: Value| {
        let s = &s;
        async move {
            call(&s.app, "POST", &uri, Some(&s.alice), Some(body))
                .await
                .0
        }
    };

    // The user overrides the type, confirms one fact, rejects one and corrects another.
    let edit = json!({ "title": "Heating oil invoice", "doc_type": "receipt", "document_date": null,
        "tags": [], "notes": null, "language": "en", "summary": invoice["summary"] });
    let etag = format!("\"{}\"", invoice["version"]);
    let (status, _, _) = raw(
        &s.app,
        "PATCH",
        &uri,
        &s.alice,
        Some(edit),
        &[("if-match", &etag)],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        post(
            format!("/api/v1/facts/{}/review", id_of("invoice_number")),
            json!({ "decision": "confirm" })
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post(
            format!("/api/v1/facts/{}/review", id_of("issuer")),
            json!({ "decision": "reject" })
        )
        .await,
        StatusCode::NO_CONTENT
    );
    let correction = json!({ "field": "total", "value": "412.5", "currency": "EUR", "replaces": id_of("total") });
    assert_eq!(
        post(format!("{uri}/facts"), correction).await,
        StatusCode::CREATED
    );
    let bad = json!({ "field": "total", "value": "412,50", "currency": "EUR" });
    assert_eq!(
        post(format!("{uri}/facts"), bad).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post(
            format!("/api/v1/facts/{}/review", id_of("invoice_number")),
            json!({ "decision": "maybe" })
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // The supplier link in the gas document is wrong; the one in the invoice is right.
    let gas_uri = format!("/api/v1/documents/{}", s.doc("mixed.pdf").await);
    let gas = s.get(&gas_uri).await;
    assert_eq!(
        post(
            format!(
                "/api/v1/mentions/{}/review",
                gas["mentions"][0]["id"].as_str().unwrap()
            ),
            json!({ "decision": "reject" })
        )
        .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post(
            format!(
                "/api/v1/mentions/{}/review",
                invoice["mentions"][0]["id"].as_str().unwrap()
            ),
            json!({ "decision": "confirm" })
        )
        .await,
        StatusCode::NO_CONTENT
    );

    // AC-17: reprocessing both documents re-runs extraction and analysis.
    assert_eq!(
        post(format!("{uri}/reprocess"), json!({})).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(format!("{gas_uri}/reprocess"), json!({})).await,
        StatusCode::ACCEPTED
    );
    s.work().await;
    let invoice = s.get(&uri).await;
    assert_eq!(invoice["doc_type"], "receipt", "user value kept");
    assert_eq!(invoice["user_fields"], json!(["doc_type"]));
    let statuses = |field: &str| {
        let mut v: Vec<String> = fact(&invoice, field)
            .iter()
            .map(|f| {
                format!(
                    "{}:{}",
                    f["origin"].as_str().unwrap(),
                    f["review_status"].as_str().unwrap()
                )
            })
            .collect();
        v.sort();
        v
    };
    assert_eq!(statuses("invoice_number"), ["model:confirmed"]);
    assert_eq!(
        statuses("issuer"),
        ["model:rejected"],
        "rejected value not suggested again"
    );
    assert_eq!(
        statuses("total"),
        ["model:rejected", "user:confirmed"],
        "412.50 = 412.5, not re-suggested"
    );
    assert_eq!(invoice["mentions"][0]["review_status"], "confirmed");
    assert_eq!(invoice["mentions"][0]["entity_status"], "confirmed");
    let gas = s.get(&gas_uri).await;
    let states: Vec<&str> = gas["mentions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["review_status"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        ["rejected"],
        "no new suggestion for a rejected mention"
    );
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM analysis_runs")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(runs, 4);

    // Viewers can read but not review.
    assistdms::create_user(&db, "carol", PW, false)
        .await
        .unwrap();
    let member = format!("/api/v1/libraries/{}/members/carol", s.library);
    call(
        &s.app,
        "PUT",
        &member,
        Some(&s.alice),
        Some(json!({ "role": "viewer" })),
    )
    .await;
    let carol = login(&s.app, "carol").await;
    let target = format!(
        "/api/v1/facts/{}/review",
        fact(&invoice, "invoice_number")[0]["id"].as_str().unwrap()
    );
    let (status, _) = call(
        &s.app,
        "POST",
        &target,
        Some(&carol),
        Some(json!({ "decision": "reject" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&s.app, "GET", &uri, Some(&carol), None).await;
    assert_eq!(status, StatusCode::OK);
}
