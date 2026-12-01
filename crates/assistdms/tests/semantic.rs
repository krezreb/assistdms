//! Semantic and hybrid search, embedding model versions and their switch-over (SPEC.md AC-06,
//! AC-17), against a fake Ollama server with deterministic "concept" embeddings. Real model
//! quality (AC-07) is measured separately on a labelled corpus.

mod common;

use std::sync::{Arc, Mutex};

use assistdms::embeddings;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use common::{PW, Setup, call, login, raw, setup};
use serde_json::{Value, json};
use sqlx::PgPool;

/// Words mapped to the same dimension mean the same thing to the fake model.
const CONCEPTS: &[&[&str]] = &[
    &[
        "prescription",
        "amoxicillin",
        "medication",
        "medicine",
        "antibiotic",
        "pharmacy",
    ],
    &[
        "water", "gas", "meter", "bill", "utility", "heating", "oil", "energy",
    ],
    &["insurance", "policy", "premium", "renewal", "cover"],
    &["invoice", "total", "due", "payment"],
];

#[derive(Default)]
struct Fake {
    /// Digest Ollama reports for every model; changing it simulates re-pulled weights.
    digest: String,
}

/// Normalized vector of concept counts; `-v2` models use the reverse dimension order.
fn embed_text(model: &str, text: &str) -> Vec<f32> {
    let mut v = vec![0.05f32; CONCEPTS.len() + 1];
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        if let Some(i) = CONCEPTS.iter().position(|c| c.contains(&word.as_str())) {
            v[i] += 1.0;
        }
    }
    if model.ends_with("-v2") {
        v.reverse();
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / norm).collect()
}

async fn fake_ollama() -> (String, Arc<Mutex<Fake>>) {
    let state = Arc::new(Mutex::new(Fake {
        digest: "sha256:aaa".into(),
    }));
    let app = Router::new()
        .route(
            "/api/tags",
            get(|State(s): State<Arc<Mutex<Fake>>>| async move {
                let digest = s.lock().unwrap().digest.clone();
                let models: Vec<Value> = ["fake-embed:latest", "fake-embed-v2:latest"]
                    .iter()
                    .map(|n| json!({ "name": n, "digest": digest }))
                    .collect();
                Json(json!({ "models": models }))
            }),
        )
        .route(
            "/api/embed",
            post(|Json(req): Json<Value>| async move {
                let model = req["model"].as_str().unwrap_or_default();
                if !model.starts_with("fake-embed") {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "error": "model not found" })),
                    );
                }
                let embeddings: Vec<Vec<f32>> = req["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| embed_text(model, t.as_str().unwrap()))
                    .collect();
                (StatusCode::OK, Json(json!({ "embeddings": embeddings })))
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, state)
}

impl Setup {
    /// Worker maintenance and jobs until the embedding state settles.
    async fn build(&self) {
        for _ in 0..3 {
            embeddings::maintain(&self.db, &self.cfg).await.unwrap();
            self.work().await;
        }
    }

    async fn models(&self) -> Vec<Value> {
        self.get("/api/v1/embedding-models")
            .await
            .as_array()
            .unwrap()
            .clone()
    }
}

fn titles(res: &Value) -> Vec<String> {
    res["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["title"].as_str().unwrap().to_owned())
        .collect()
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn hybrid_search_finds_meaning_and_keeps_exact_identifiers_first(db: PgPool) {
    let (url, _) = fake_ollama().await;
    let files = ["digital.pdf", "scanned.pdf", "mixed.pdf", "fax.tif"];
    let s = setup(&db, &files, |cfg| {
        cfg.ollama_url = Some(url.clone());
        cfg.embed_model = Some("fake-embed".into());
    })
    .await;
    s.work().await;

    // Before any model is active, hybrid search degrades to keyword search and says so.
    let res = s.search_mode(&s.alice, "medication", "hybrid").await;
    assert_eq!(res["mode"], "keyword");
    assert!(
        res["warnings"][0]
            .as_str()
            .unwrap()
            .contains("no embedding model is active"),
        "{res}"
    );
    assert_eq!(res["results"], json!([]));

    // The worker registers the model, embeds everything, then activates it.
    s.build().await;
    let models = s.models().await;
    assert_eq!(models.len(), 1);
    assert_eq!(
        (
            models[0]["status"].as_str(),
            models[0]["dimensions"].as_i64()
        ),
        (Some("active"), Some(5))
    );
    assert_eq!(
        (models[0]["covered"].as_i64(), models[0]["total"].as_i64()),
        (Some(4), Some(4))
    );

    // AC-06: meaning without the exact words.
    let res = s.search_mode(&s.alice, "medication", "hybrid").await;
    assert_eq!(res["mode"], "hybrid");
    assert_eq!(titles(&res)[0], "scanned.pdf", "{res}");
    assert_eq!(res["results"][0]["matched"], json!(["semantic"]));
    let res = s.search_mode(&s.alice, "insurance cover", "semantic").await;
    assert_eq!(titles(&res)[0], "fax.tif", "{res}");
    assert_eq!(
        s.search_mode(&s.alice, "medication", "keyword").await["results"],
        json!([])
    );

    // Exact identifiers stay on top of the fused list.
    let res = s.search_mode(&s.alice, "INV 2025 0042", "hybrid").await;
    assert_eq!(titles(&res)[0], "digital.pdf");
    assert_eq!(res["results"][0]["exact"], true);

    // Vectors are library scoped like everything else.
    assistdms::create_user(&db, "bob", PW, false).await.unwrap();
    let bob = login(&s.app, "bob").await;
    assert_eq!(
        s.search_mode(&bob, "medication", "semantic").await["results"],
        json!([])
    );
    let (status, _) = call(&s.app, "GET", "/api/v1/embedding-models", Some(&bob), None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "models are instance-admin only"
    );
}

#[sqlx::test(migrator = "assistdms::MIGRATOR")]
async fn a_new_model_is_built_beside_the_active_one_and_edits_survive(db: PgPool) {
    let (url, fake) = fake_ollama().await;
    let mut s = setup(&db, &["digital.pdf", "scanned.pdf"], |cfg| {
        cfg.ollama_url = Some(url.clone());
        cfg.embed_model = Some("fake-embed".into());
    })
    .await;
    s.work().await;
    s.build().await;
    let scanned = s.doc("scanned.pdf").await;
    let uri = format!("/api/v1/documents/{scanned}");
    let edit = json!({ "title": "Antibiotics", "tags": ["health"], "document_date": null, "doc_type": null, "notes": null });
    let (status, _, _) = raw(
        &s.app,
        "PATCH",
        &uri,
        &s.alice,
        Some(edit),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The worker is reconfigured for a new model; it builds while the old one serves searches.
    s.cfg.embed_model = Some("fake-embed-v2".into());
    s.build().await;
    let models = s.models().await;
    let status_of = |name: &str| {
        models.iter().find(|m| m["name"] == name).unwrap()["status"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        (status_of("fake-embed"), status_of("fake-embed-v2")),
        ("active".into(), "ready".into())
    );
    let res = s.search_mode(&s.alice, "medication", "semantic").await;
    assert_eq!(titles(&res)[0], "Antibiotics");

    // An admin switches over; the old model is retired, not deleted.
    let v2 = models
        .iter()
        .find(|m| m["name"] == "fake-embed-v2")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("/api/v1/embedding-models/{v2}/activate"),
        Some(&s.alice),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let res = s.search_mode(&s.alice, "medication", "hybrid").await;
    assert_eq!(
        (res["mode"].as_str(), titles(&res)[0].as_str()),
        (Some("hybrid"), "Antibiotics")
    );

    // AC-17: reprocessing replaces text and vectors but keeps the user's metadata.
    let (status, _) = call(
        &s.app,
        "POST",
        &format!("{uri}/reprocess"),
        Some(&s.alice),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    s.work().await;
    let detail = s.get(&uri).await;
    assert_eq!(
        (detail["title"].as_str(), detail["tags"].clone()),
        (Some("Antibiotics"), json!(["health"]))
    );
    let res = s.search_mode(&s.alice, "medication", "semantic").await;
    assert_eq!(titles(&res)[0], "Antibiotics");

    // Rolling back needs the old model to catch up first.
    s.cfg.embed_model = Some("fake-embed".into());
    embeddings::maintain(&s.db, &s.cfg).await.unwrap();
    let v1 = models.iter().find(|m| m["name"] == "fake-embed").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let activate = format!("/api/v1/embedding-models/{v1}/activate");
    let (status, _) = call(&s.app, "POST", &activate, Some(&s.alice), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    s.build().await;
    let (status, _) = call(&s.app, "POST", &activate, Some(&s.alice), None).await;
    assert_eq!(status, StatusCode::OK);

    // Re-pulled weights under the same name are not comparable: semantic search stops,
    // keyword search carries on.
    fake.lock().unwrap().digest = "sha256:bbb".into();
    let res = s.search_mode(&s.alice, "INV-2025/0042", "hybrid").await;
    assert_eq!(res["mode"], "keyword");
    assert!(
        res["warnings"][0]
            .as_str()
            .unwrap()
            .contains("no longer serves"),
        "{res}"
    );
    assert_eq!(titles(&res)[0], "digital.pdf");
}
