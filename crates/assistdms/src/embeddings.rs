//! Passage chunking, local embeddings through Ollama, and embedding model versions
//! (SPEC.md §5.2, §7.1, §10.1).
//!
//! The worker registers the configured model by name and digest, embeds every current
//! revision in the background, and activates the model once coverage is complete if no other
//! model is active; otherwise an instance admin switches over. Searches embed the query with
//! whichever model is active, so a new model is built while the old one keeps serving.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use pgvector::Vector;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgExecutor, PgPool};
use uuid::Uuid;

use crate::{
    ApiError, AppState, Config, audit,
    auth::CurrentUser,
    jobs::{self, Done, Job},
};

/// Passage size in words (roughly 400 tokens), and words repeated when a paragraph is split.
const MAX_WORDS: usize = 300;
const MIN_WORDS: usize = 150;
const OVERLAP_WORDS: usize = 50;
const BATCH: usize = 16;
const EMBED_TIMEOUT: Duration = Duration::from_secs(120);
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------------------------
// Chunking

/// Splits page text into passages, preferring paragraph ends. Returns character offsets
/// `(start, end)` into `text`.
pub fn chunk_page(text: &str) -> Vec<(usize, usize)> {
    // (start byte, end byte, ends a paragraph)
    let mut words: Vec<(usize, usize, bool)> = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), '\n')]) {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                words.push((s, i, false));
                start = None;
            }
            _ => {}
        }
    }
    for w in 0..words.len() {
        let gap = &text[words[w].1..words.get(w + 1).map_or(text.len(), |n| n.0)];
        words[w].2 = gap.matches('\n').count() >= 2 || w + 1 == words.len();
    }
    let char_at = |byte: usize| text[..byte].chars().count();
    let mut chunks = Vec::new();
    let mut first = 0;
    while first < words.len() {
        let limit = (first + MAX_WORDS).min(words.len());
        let paragraph_end = (first + MIN_WORDS..limit)
            .rev()
            .find(|&w| words[w].2)
            .map(|w| w + 1);
        let end = paragraph_end.unwrap_or(limit);
        chunks.push((char_at(words[first].0), char_at(words[end - 1].1)));
        first = if paragraph_end.is_some() || end == words.len() {
            end
        } else {
            end - OVERLAP_WORDS
        };
    }
    chunks
}

// ---------------------------------------------------------------------------------------------
// Ollama adapter

pub(crate) fn client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    // Never through a proxy: the inference service is local by policy (SPEC.md §13.2).
    reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
}

/// Embeds texts with an Ollama model; vectors come back L2-normalized.
async fn embed(
    url: &str,
    model: &str,
    input: &[&str],
    timeout: Duration,
) -> anyhow::Result<Vec<Vec<f32>>> {
    #[derive(Deserialize)]
    struct Response {
        embeddings: Vec<Vec<f32>>,
    }
    let res = client(timeout)?
        .post(format!("{url}/api/embed"))
        .json(&json!({ "model": model, "input": input, "truncate": true }))
        .send()
        .await?;
    if !res.status().is_success() {
        let status = res.status();
        let body: String = res
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        anyhow::bail!("Ollama embed failed ({status}): {body}");
    }
    let out: Response = res.json().await?;
    anyhow::ensure!(
        out.embeddings.len() == input.len(),
        "Ollama returned the wrong number of vectors"
    );
    Ok(out.embeddings)
}

/// Digest of the model Ollama currently serves under `name`, if it has it.
pub(crate) async fn digest(url: &str, name: &str) -> anyhow::Result<Option<String>> {
    #[derive(Deserialize)]
    struct Tags {
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
        digest: String,
    }
    let tags: Tags = client(QUERY_TIMEOUT)?
        .get(format!("{url}/api/tags"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let full = if name.contains(':') {
        name.to_owned()
    } else {
        format!("{name}:latest")
    };
    Ok(tags
        .models
        .into_iter()
        .find(|t| t.name == full)
        .map(|t| t.digest))
}

// ---------------------------------------------------------------------------------------------
// Background work

#[derive(FromRow)]
struct Model {
    id: Uuid,
    name: String,
    digest: String,
    dimensions: i32,
    status: String,
}

/// Queues embedding of a newly extracted revision for every model in use.
pub async fn enqueue_revision(db: impl PgExecutor<'_>, revision_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO jobs (kind, idempotency_key, payload) \
         SELECT 'embed_revision', 'embed:' || m.id || ':' || $1, \
           jsonb_build_object('revision_id', $1, 'model_id', m.id) \
         FROM embedding_models m WHERE m.status <> 'retired' \
         ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
         DO NOTHING",
    )
    .bind(revision_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Periodic worker task: registers the configured model, queues backfill for models in use,
/// and activates a model once it covers every current revision.
pub async fn maintain(db: &PgPool, cfg: &Config) -> anyhow::Result<()> {
    let (Some(url), Some(name)) = (&cfg.ollama_url, &cfg.embed_model) else {
        return Ok(());
    };
    let Some(digest) = digest(url, name).await? else {
        tracing::warn!(
            model = name,
            "embedding model is not available in Ollama; pull it first"
        );
        return Ok(());
    };
    let known: Option<Model> = sqlx::query_as(
        "SELECT id, name, digest, dimensions, status FROM embedding_models \
         WHERE provider = 'ollama' AND name = $1 AND digest = $2",
    )
    .bind(name)
    .bind(&digest)
    .fetch_optional(db)
    .await?;
    match known {
        None => {
            let probe = embed(url, name, &["dimension probe"], QUERY_TIMEOUT).await?;
            sqlx::query(
                "INSERT INTO embedding_models (provider, name, digest, dimensions) \
                 VALUES ('ollama', $1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(name)
            .bind(&digest)
            .bind(probe[0].len() as i32)
            .execute(db)
            .await?;
            tracing::info!(model = name, digest, "registered embedding model");
        }
        // Configured again after being replaced: rebuild it, admin decides on activation.
        Some(m) if m.status == "retired" => {
            sqlx::query("UPDATE embedding_models SET status = 'building' WHERE id = $1")
                .bind(m.id)
                .execute(db)
                .await?;
        }
        Some(_) => {}
    }

    let models: Vec<Model> = sqlx::query_as(
        "SELECT id, name, digest, dimensions, status FROM embedding_models WHERE status <> 'retired'",
    )
    .fetch_all(db)
    .await?;
    for model in models {
        // Backfill runs below newly discovered documents (SPEC.md §8 priority classes).
        let queued = sqlx::query(
            "INSERT INTO jobs (kind, idempotency_key, payload, priority) \
             SELECT 'embed_revision', 'embed:' || $1 || ':' || r.id, \
               jsonb_build_object('revision_id', r.id, 'model_id', $1), -1 \
             FROM documents d JOIN document_revisions r ON r.id = d.current_revision_id \
             WHERE r.extraction_status IN ('done', 'partial') AND NOT EXISTS ( \
               SELECT 1 FROM revision_embeddings e WHERE e.revision_id = r.id AND e.model_id = $1) \
             LIMIT 1000 \
             ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
             DO NOTHING",
        )
        .bind(model.id)
        .execute(db)
        .await?
        .rows_affected();
        let uncovered = uncovered(db, model.id).await?;
        if queued > 0 {
            tracing::info!(
                model = model.name,
                queued,
                uncovered,
                "embedding backfill queued"
            );
        }
        if model.status == "building" && uncovered == 0 {
            sqlx::query(
                "UPDATE embedding_models SET \
                   status = CASE WHEN EXISTS (SELECT 1 FROM embedding_models WHERE status = 'active') \
                     THEN 'ready' ELSE 'active' END, \
                   activated_at = CASE WHEN EXISTS (SELECT 1 FROM embedding_models WHERE status = 'active') \
                     THEN NULL ELSE now() END \
                 WHERE id = $1",
            )
            .bind(model.id)
            .execute(db)
            .await?;
            tracing::info!(model = model.name, "embedding model built");
        }
    }
    Ok(())
}

/// Current extracted revisions the model has not embedded yet.
async fn uncovered(db: &PgPool, model: Uuid) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM documents d JOIN document_revisions r ON r.id = d.current_revision_id \
         WHERE r.extraction_status IN ('done', 'partial') AND NOT EXISTS ( \
           SELECT 1 FROM revision_embeddings e WHERE e.revision_id = r.id AND e.model_id = $1)",
    )
    .bind(model)
    .fetch_one(db)
    .await
}

/// Handles an `embed_revision` job: chunks the page text if needed, embeds the chunks the
/// model lacks, and records coverage, all published with job completion.
pub async fn run(db: &PgPool, cfg: &Config, job: &Job) -> anyhow::Result<Done> {
    let revision_id: Uuid = serde_json::from_value(job.payload["revision_id"].clone())?;
    let model_id: Uuid = serde_json::from_value(job.payload["model_id"].clone())?;
    let model: Option<Model> = sqlx::query_as(
        "SELECT id, name, digest, dimensions, status FROM embedding_models \
         WHERE id = $1 AND status <> 'retired'",
    )
    .bind(model_id)
    .fetch_optional(db)
    .await?;
    let Some(model) = model else {
        return Ok(Done::Pending); // retired or removed since queued
    };
    let url = cfg
        .ollama_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("OLLAMA_URL is not set"))?;
    anyhow::ensure!(
        digest(url, &model.name).await?.as_deref() == Some(model.digest.as_str()),
        "Ollama no longer serves {} with digest {}",
        model.name,
        model.digest
    );
    ensure_chunks(db, revision_id).await?;

    let missing: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT c.id, c.text FROM chunks c WHERE c.revision_id = $1 AND NOT EXISTS ( \
           SELECT 1 FROM chunk_embeddings e WHERE e.chunk_id = c.id AND e.model_id = $2) \
         ORDER BY c.ordinal",
    )
    .bind(revision_id)
    .bind(model.id)
    .fetch_all(db)
    .await?;
    let mut vectors = Vec::with_capacity(missing.len());
    for batch in missing.chunks(BATCH) {
        let texts: Vec<&str> = batch.iter().map(|(_, t)| t.as_str()).collect();
        for v in embed(url, &model.name, &texts, EMBED_TIMEOUT).await? {
            anyhow::ensure!(
                v.len() == model.dimensions as usize,
                "{} returned {} dimensions, expected {}",
                model.name,
                v.len(),
                model.dimensions
            );
            vectors.push(Vector::from(v));
        }
    }

    let mut tx = db.begin().await?;
    if !jobs::complete(&mut *tx, job).await? {
        tracing::warn!("lease lost; embeddings discarded");
        return Ok(Done::Completed);
    }
    for ((chunk_id, _), vector) in missing.iter().zip(vectors) {
        sqlx::query(
            "INSERT INTO chunk_embeddings (model_id, chunk_id, library_id, embedding) \
             SELECT $1, c.id, c.library_id, $3 FROM chunks c WHERE c.id = $2 \
             ON CONFLICT DO NOTHING",
        )
        .bind(model.id)
        .bind(chunk_id)
        .bind(vector)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO revision_embeddings (revision_id, model_id, chunk_count) \
         SELECT $1, $2, count(*) FROM chunks WHERE revision_id = $1 \
         ON CONFLICT (revision_id, model_id) DO UPDATE SET chunk_count = EXCLUDED.chunk_count",
    )
    .bind(revision_id)
    .bind(model.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Done::Completed)
}

/// Builds the revision's chunks from its pages, once per extraction.
async fn ensure_chunks(db: &PgPool, revision_id: Uuid) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    // Serializes chunking of one revision between models' jobs.
    let lock: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM document_revisions WHERE id = $1 FOR UPDATE")
            .bind(revision_id)
            .fetch_optional(&mut *tx)
            .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM chunks WHERE revision_id = $1)")
            .bind(revision_id)
            .fetch_one(&mut *tx)
            .await?;
    if lock.is_none() || exists {
        return Ok(());
    }
    let pages: Vec<(i32, String)> =
        sqlx::query_as("SELECT page_no, text FROM pages WHERE revision_id = $1 ORDER BY page_no")
            .bind(revision_id)
            .fetch_all(&mut *tx)
            .await?;
    let mut ordinal = 0;
    for (page_no, text) in pages {
        let chars: Vec<char> = text.chars().collect();
        for (start, end) in chunk_page(&text) {
            let chunk: String = chars[start..end].iter().collect();
            ordinal += 1;
            sqlx::query(
                "INSERT INTO chunks (library_id, revision_id, page_no, ordinal, start_offset, \
                   end_offset, text, text_hash) \
                 SELECT library_id, id, $2, $3, $4, $5, $6, $7 FROM document_revisions WHERE id = $1",
            )
            .bind(revision_id)
            .bind(page_no)
            .bind(ordinal)
            .bind(start as i32)
            .bind(end as i32)
            .bind(&chunk)
            .bind(Sha256::digest(chunk.as_bytes()).to_vec())
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await
}

// ---------------------------------------------------------------------------------------------
// Search side

/// Embeds a search query with the active model. `Err` explains why semantic search is
/// unavailable; keyword search still works.
pub async fn query_vector(
    db: &PgPool,
    cfg: &Config,
    query: &str,
) -> Result<(Uuid, Vector), String> {
    let url = cfg
        .ollama_url
        .as_deref()
        .ok_or("semantic search is not configured")?;
    let model: Option<Model> = sqlx::query_as(
        "SELECT id, name, digest, dimensions, status FROM embedding_models WHERE status = 'active'",
    )
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    let model = model.ok_or("no embedding model is active yet")?;
    let unavailable = |e: anyhow::Error| {
        tracing::warn!(error = format!("{e:#}"), "query embedding failed");
        format!("the embedding model {} is unavailable", model.name)
    };
    // Vectors from other weights are not comparable, even under the same model name.
    if digest(url, &model.name)
        .await
        .map_err(unavailable)?
        .as_deref()
        != Some(&model.digest)
    {
        return Err(format!(
            "Ollama no longer serves the active model {}",
            model.name
        ));
    }
    let mut vectors = embed(url, &model.name, &[query], QUERY_TIMEOUT)
        .await
        .map_err(unavailable)?;
    Ok((model.id, Vector::from(vectors.remove(0))))
}

// ---------------------------------------------------------------------------------------------
// Admin API

#[derive(Serialize, FromRow)]
pub(crate) struct ModelRow {
    id: Uuid,
    provider: String,
    name: String,
    digest: String,
    dimensions: i32,
    status: String,
    created_at: DateTime<Utc>,
    activated_at: Option<DateTime<Utc>>,
    covered: i64,
    total: i64,
}

const MODELS: &str = "SELECT m.id, m.provider, m.name, m.digest, m.dimensions, m.status, m.created_at, \
       m.activated_at, \
       (SELECT count(*) FROM documents d JOIN revision_embeddings e \
          ON e.revision_id = d.current_revision_id AND e.model_id = m.id) AS covered, \
       (SELECT count(*) FROM documents d JOIN document_revisions r ON r.id = d.current_revision_id \
          WHERE r.extraction_status IN ('done', 'partial')) AS total \
     FROM embedding_models m";

fn require_instance_admin(user: &CurrentUser) -> Result<(), ApiError> {
    if user.is_admin {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, "instance admins only"))
    }
}

/// Embedding models with coverage of current documents (instance admins).
pub(crate) async fn list_models(
    State(st): State<AppState>,
    user: CurrentUser,
) -> Result<Json<Vec<ModelRow>>, ApiError> {
    require_instance_admin(&user)?;
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{MODELS} ORDER BY m.created_at DESC"
    )))
    .fetch_all(&st.db)
    .await?;
    Ok(Json(rows))
}

/// Switches semantic search to a fully built model; the previous one is retired but kept.
pub(crate) async fn activate_model(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    require_instance_admin(&user)?;
    let mut tx = st.db.begin().await?;
    // Serializes activations.
    sqlx::query("LOCK TABLE embedding_models IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let model: ModelRow = sqlx::query_as(sqlx::AssertSqlSafe(format!("{MODELS} WHERE m.id = $1")))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "model not found"))?;
    if model.status == "active" {
        return Ok(Json(json!({ "id": id, "status": "active" })));
    }
    if model.covered < model.total {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "the model has not embedded every document yet",
        ));
    }
    sqlx::query("UPDATE embedding_models SET status = 'retired' WHERE status = 'active'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE embedding_models SET status = 'active', activated_at = now() WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let details = json!({ "name": model.name, "digest": model.digest });
    audit(
        &mut *tx,
        Some(user.id),
        "embedding_model.activate",
        None,
        Some(id),
        details,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id, "status": "active" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_respect_paragraphs_size_and_overlap() {
        assert!(chunk_page("  \n ").is_empty());
        let short = "Invoice 42\n\nTotal due";
        assert_eq!(chunk_page(short), vec![(0, short.chars().count())]);

        // Two paragraphs of 200 words: split at the paragraph end, no overlap.
        let para = vec!["wörd"; 200].join(" ");
        let text = format!("{para}\n\n{para}");
        let chunks = chunk_page(&text);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], (0, para.chars().count()));
        assert_eq!(chunks[1].1, text.chars().count());

        // One paragraph of 700 words: 300-word windows overlapping by 50.
        let long = (0..700)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_page(&long);
        let words =
            |(s, e): (usize, usize)| long[s..e].split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(chunks.len(), 3);
        assert_eq!(words(chunks[0]).len(), 300);
        assert_eq!(words(chunks[1])[0], "w250");
        assert_eq!(words(chunks[2]).last().unwrap(), "w699");
    }
}
