//! The assistant against a fake Ollama (SPEC.md §9.2–9.3, AC-11 plumbing, AC-12): validated
//! plans, exact totals by currency with duplicates and gaps reported, citation checking,
//! library scope, and the document text kept out of the system prompt. Real answer quality is
//! measured with a local model on a labelled corpus.

mod common;

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use common::{PW, Setup, login, raw, setup};
use serde_json::{Value, json};
use sqlx::PgPool;

type Seen = Arc<Mutex<Vec<Value>>>;

/// Plans like a model would for a few question shapes, and streams a fixed answer with one
/// valid and one invented citation.
async fn fake_ollama(seen: Seen) -> String {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async { Json(json!({ "models": [{ "name": "fake-chat:latest", "digest": "sha256:c" }] })) }),
        )
        .route(
            "/api/chat",
            post(move |Json(req): Json<Value>| {
                let seen = seen.clone();
                async move {
                    seen.lock().unwrap().push(req.clone());
                    let question = req["messages"][1]["content"].as_str().unwrap_or("").to_lowercase();
                    if req.get("format").is_some() {
                        let plan = if question.contains("how much") {
                            json!({ "tool": "sum_invoice_totals", "doc_type": "invoice", "year": 2025, "date_from": null, "date_to": null, "issuer": null, "search": "invoice total" })
                        } else if question.contains("how many") {
                            json!({ "tool": "count_documents", "doc_type": "invoice", "year": null, "date_from": "not a date", "date_to": null, "issuer": null, "search": null })
                        } else {
                            json!({ "tool": "drop_tables", "doc_type": "nonsense", "year": null, "date_from": null, "date_to": null, "issuer": null, "search": null })
                        };
                        let body = json!({ "message": { "role": "assistant", "content": plan.to_string() }, "done": true });
                        return Json(body).into_response();
                    }
                    let lines = [
                        json!({ "message": { "content": "The 2025 invoices total 512.50 EUR [E1] " }, "done": false }),
                        json!({ "message": { "content": "and 50.25 USD [E3]. One more claim [E99]." }, "done": false }),
                        json!({ "done": true, "eval_count": 20, "eval_duration": 2_000_000_000u64 }),
                    ];
                    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
                    ([(header::CONTENT_TYPE, "application/x-ndjson")], body).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// (event name, data) pairs of an SSE body.
fn events(body: &[u8]) -> Vec<(String, Value)> {
    String::from_utf8_lossy(body)
        .split("\n\n")
        .filter_map(|block| {
            let mut name = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(n) = line.strip_prefix("event: ") {
                    name = Some(n.to_owned());
                } else if let Some(d) = line.strip_prefix("data: ") {
                    data.push_str(d);
                }
            }
            Some((name?, serde_json::from_str(&data).ok()?))
        })
        .collect()
}

fn first<'a>(events: &'a [(String, Value)], name: &str) -> &'a Value {
    &events
        .iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no {name} in {events:?}"))
        .1
}

async fn ask(
    s: &Setup,
    session: &common::Session,
    question: &str,
) -> (StatusCode, Vec<(String, Value)>) {
    let body = json!({ "question": question });
    let (status, _, bytes) = raw(&s.app, "POST", "/api/v1/ask", session, Some(body), &[]).await;
    (status, events(&bytes))
}

/// Type, date and confirmed facts, as a reviewer would enter them.
async fn describe(s: &Setup, title: &str, date: &str, facts: &[(&str, &str, Option<&str>)]) {
    let uri = format!("/api/v1/documents/{}", s.doc(title).await);
    let detail = s.get(&uri).await;
    let edit = json!({ "title": title, "doc_type": "invoice", "document_date": date, "tags": [], "notes": null });
    let etag = format!("\"{}\"", detail["version"]);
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
    for (field, value, currency) in facts {
        let body = json!({ "field": field, "value": value, "currency": currency });
        let (status, _, _) = raw(
            &s.app,
            "POST",
            &format!("{uri}/facts"),
            &s.alice,
            Some(body),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn totals_are_exact_and_citations_are_checked(db: PgPool) {
    let seen: Seen = Arc::default();
    let url = fake_ollama(seen.clone()).await;
    let files = [
        "digital.pdf",
        "mixed.pdf",
        "scanned.pdf",
        "note.png",
        "photo.jpg",
        "fax.tif",
    ];
    let s = setup(&db, &files, |cfg| {
        cfg.ollama_url = Some(url);
        cfg.ask_model = Some("fake-chat".into());
    })
    .await;
    s.work().await;
    describe(
        &s,
        "digital.pdf",
        "2025-02-12",
        &[
            ("total", "412.50", Some("EUR")),
            ("invoice_number", "INV-2025/0042", None),
        ],
    )
    .await;
    describe(
        &s,
        "mixed.pdf",
        "2025-05-01",
        &[
            ("total", "100", Some("EUR")),
            ("invoice_number", "W-1", None),
        ],
    )
    .await;
    describe(
        &s,
        "scanned.pdf",
        "2025-07-01",
        &[("total", "50.25", Some("USD"))],
    )
    .await;
    describe(&s, "note.png", "2025-03-03", &[]).await;
    // The same invoice scanned twice: counted once.
    describe(
        &s,
        "photo.jpg",
        "2025-02-20",
        &[
            ("total", "412.5", Some("EUR")),
            ("invoice_number", "inv 2025 0042", None),
        ],
    )
    .await;
    describe(
        &s,
        "fax.tif",
        "2024-12-31",
        &[("total", "999", Some("EUR"))],
    )
    .await;

    let (status, ev) = ask(&s, &s.alice, "How much did we spend on invoices in 2025?").await;
    assert_eq!(status, StatusCode::OK);
    let tool = first(&ev, "tool_result");
    assert_eq!(
        tool["by_currency"],
        json!([
            { "currency": "EUR", "total": "512.50", "invoices": 2 },
            { "currency": "USD", "total": "50.25", "invoices": 1 },
        ]),
        "{tool}"
    );
    assert_eq!(tool["without_total"], json!(["note.png"]));
    assert_eq!(tool["duplicates_skipped"], json!(["photo.jpg"]));
    assert!(
        tool["coverage"]
            .to_string()
            .contains("payment is not verified")
    );
    let cited: Vec<&Value> = ev
        .iter()
        .filter(|(n, _)| n == "citation")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(cited[0]["id"], "E1");
    assert_eq!(cited[0]["title"], "digital.pdf");
    assert_eq!(cited[2]["title"], "scanned.pdf");
    let answer: String = ev
        .iter()
        .filter(|(n, _)| n == "delta")
        .map(|(_, v)| v["text"].as_str().unwrap())
        .collect();
    assert!(answer.contains("512.50 EUR [E1]"));
    let done = first(&ev, "completed");
    assert_eq!(done["citations"], json!(["E1", "E3"]));
    assert_eq!(done["invalid_citations"], json!(["E99"]));
    assert_eq!(done["tokens_per_second"], 10.0);
    assert!(
        ev.iter()
            .any(|(n, v)| n == "warning" && v["message"].as_str().unwrap().contains("E99"))
    );

    // Document text and tool results go to the user message only, never the system prompt.
    {
        let requests = seen.lock().unwrap();
        let answer_req = requests.iter().find(|r| r["stream"] == true).unwrap();
        assert!(
            !answer_req["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("INV-2025")
        );
        assert!(
            answer_req["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("512.50")
        );
    }

    // Counts are exact; an invalid date from the planner is dropped, not trusted.
    let (_, ev) = ask(&s, &s.alice, "How many invoices do we have?").await;
    let tool = first(&ev, "tool_result");
    assert_eq!(
        (tool["count"].as_i64(), tool["filters"]["date_from"].clone()),
        (Some(6), Value::Null)
    );

    // An unknown tool from the planner means plain retrieval.
    let (_, ev) = ask(&s, &s.alice, "What is the heating oil invoice number?").await;
    assert!(ev.iter().all(|(n, _)| n != "tool_result"));
    assert!(
        ev.iter()
            .any(|(n, v)| n == "citation" && v["title"] == "digital.pdf")
    );

    // Another user sees nothing of this library: no totals, no evidence (AC-12).
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let bob = login(&s.app, "bob").await;
    let (_, ev) = ask(&s, &bob, "How much did we spend on invoices in 2025?").await;
    assert_eq!(first(&ev, "tool_result")["by_currency"], json!([]));
    assert!(ev.iter().all(|(n, _)| n != "citation"));
    let (_, ev) = ask(&s, &bob, "What is the heating oil invoice number?").await;
    assert!(
        first(&ev, "delta")["text"]
            .as_str()
            .unwrap()
            .contains("nothing")
    );
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn the_assistant_needs_a_local_model(db: PgPool) {
    let s = setup(&db, &[], |_| {}).await;
    let body = json!({ "question": "anything?" });
    let (status, _, _) = raw(&s.app, "POST", "/api/v1/ask", &s.alice, Some(body), &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, _) = raw(
        &s.app,
        "POST",
        "/api/v1/ask",
        &s.alice,
        Some(json!({ "question": " " })),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
