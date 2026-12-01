//! Durable PostgreSQL job queue with leases (SPEC.md §8).
//!
//! Claims use `FOR UPDATE SKIP LOCKED` in a short statement; no transaction spans the work.
//! A lease token fences completion: a worker whose lease expired and was reclaimed cannot
//! mark the job done. Delivery is at-least-once, so handlers must be idempotent.

use std::time::Duration;

use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use tracing::Instrument;
use uuid::Uuid;

use crate::{Config, analyze, embeddings, extract, filing, scan};

const LEASE: Duration = Duration::from_secs(60);
const IDLE_POLL: Duration = Duration::from_secs(2);
const SCHEDULE_EVERY: Duration = Duration::from_secs(30);
/// Jobs the worker runs. File moves are not among them: only the filer has write access.
const KINDS: &[&str] = &[
    "scan_source",
    "extract_revision",
    "embed_revision",
    "analyze_revision",
];
const FILER_KINDS: &[&str] = &["file_operation"];

#[derive(sqlx::FromRow)]
pub struct Job {
    pub id: Uuid,
    pub kind: String,
    pub payload: Value,
    pub lease_token: Uuid,
    pub attempts: i32,
    pub max_attempts: i32,
}

/// Enqueues a job unless one with the same key is already queued or running.
/// Returns the live job's id either way.
pub async fn enqueue(db: &PgPool, kind: &str, key: &str, payload: Value) -> sqlx::Result<Uuid> {
    let mut tx = db.begin().await?;
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO jobs (kind, idempotency_key, payload) VALUES ($1, $2, $3::jsonb) \
         ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
         DO NOTHING RETURNING id",
    )
    .bind(kind)
    .bind(key)
    .bind(payload.to_string())
    .fetch_optional(&mut *tx)
    .await?;
    let id = match inserted {
        Some(id) => id,
        None => {
            sqlx::query_scalar(
                "SELECT id FROM jobs WHERE idempotency_key = $1 \
                 AND state IN ('queued', 'running', 'retry_wait')",
            )
            .bind(key)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    tx.commit().await?;
    Ok(id)
}

/// Queues text extraction for a new revision, inside the cataloguing transaction.
pub async fn enqueue_extraction(db: impl PgExecutor<'_>, revision_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO jobs (kind, idempotency_key, payload) \
         VALUES ('extract_revision', 'extract:' || $1, jsonb_build_object('revision_id', $1)) \
         ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
         DO NOTHING",
    )
    .bind(revision_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Claims the most urgent due job, including running jobs whose lease expired.
pub async fn claim(db: &PgPool, kinds: &[&str], lease: Duration) -> sqlx::Result<Option<Job>> {
    sqlx::query_as(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1, \
           lease_token = gen_random_uuid(), lease_expires_at = now() + make_interval(secs => $2) \
         WHERE id = (SELECT id FROM jobs WHERE kind = ANY($1) AND ( \
             (state IN ('queued', 'retry_wait') AND run_after <= now()) \
             OR (state = 'running' AND lease_expires_at < now())) \
           ORDER BY priority DESC, run_after LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id, kind, payload, lease_token, attempts, max_attempts",
    )
    .bind(kinds)
    .bind(lease.as_secs_f64())
    .fetch_optional(db)
    .await
}

/// Extends the lease. False means the lease was lost and the work must stop.
pub async fn heartbeat(db: &PgPool, job: &Job, lease: Duration) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE jobs SET lease_expires_at = now() + make_interval(secs => $3) \
         WHERE id = $1 AND lease_token = $2 AND state = 'running'",
    )
    .bind(job.id)
    .bind(job.lease_token)
    .bind(lease.as_secs_f64())
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Marks the job succeeded. False if this worker no longer holds the lease.
pub async fn complete(db: impl PgExecutor<'_>, job: &Job) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE jobs SET state = 'succeeded', finished_at = now(), lease_token = NULL \
         WHERE id = $1 AND lease_token = $2 AND state = 'running'",
    )
    .bind(job.id)
    .bind(job.lease_token)
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Schedules a retry with exponential backoff and jitter, or fails the job for good.
pub async fn fail(db: &PgPool, job: &Job, error: &str) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE jobs SET lease_token = NULL, last_error = $3, \
           state = CASE WHEN attempts >= max_attempts THEN 'failed' ELSE 'retry_wait' END, \
           finished_at = CASE WHEN attempts >= max_attempts THEN now() END, \
           run_after = now() + make_interval(secs => least(3600, 10 * 2 ^ attempts) * (0.5 + random())) \
         WHERE id = $1 AND lease_token = $2 AND state = 'running'",
    )
    .bind(job.id)
    .bind(job.lease_token)
    .bind(error)
    .execute(db)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Worker process: schedules periodic scans and runs jobs until stopped.
// ponytail: polls every IDLE_POLL; add LISTEN/NOTIFY if pickup latency matters.
pub async fn run_worker(db: PgPool, cfg: Config) -> anyhow::Result<()> {
    let mut next_schedule = tokio::time::Instant::now();
    loop {
        if tokio::time::Instant::now() >= next_schedule {
            schedule_due_scans(&db).await?;
            if let Err(e) = embeddings::maintain(&db, &cfg).await {
                tracing::warn!(error = format!("{e:#}"), "embedding maintenance failed");
            }
            if let Err(e) = analyze::maintain(&db, &cfg).await {
                tracing::warn!(error = format!("{e:#}"), "analysis backfill failed");
            }
            if let Err(e) = filing::maintain(&db, &cfg).await {
                tracing::warn!(error = format!("{e:#}"), "filing proposals failed");
            }
            next_schedule += SCHEDULE_EVERY;
        }
        if !work_once(&db, &cfg).await? {
            tokio::time::sleep(IDLE_POLL).await;
        }
    }
}

/// Filer process: executes approved file moves, the only writes to sources.
pub async fn run_filer(db: PgPool, cfg: Config) -> anyhow::Result<()> {
    loop {
        if !filer_once(&db, &cfg).await? {
            tokio::time::sleep(IDLE_POLL).await;
        }
    }
}

/// Runs one due worker job, if any. Returns whether there was one.
pub async fn work_once(db: &PgPool, cfg: &Config) -> anyhow::Result<bool> {
    work_once_of(db, cfg, KINDS).await
}

/// Runs one due file move, if any.
pub async fn filer_once(db: &PgPool, cfg: &Config) -> anyhow::Result<bool> {
    work_once_of(db, cfg, FILER_KINDS).await
}

async fn work_once_of(db: &PgPool, cfg: &Config, kinds: &[&str]) -> anyhow::Result<bool> {
    match claim(db, kinds, LEASE).await? {
        Some(job) => run_one(db, cfg, job).await.map(|()| true),
        None => Ok(false),
    }
}

pub async fn run_one(db: &PgPool, cfg: &Config, job: Job) -> anyhow::Result<()> {
    let span = tracing::info_span!("job", id = %job.id, kind = %job.kind, attempt = job.attempts);
    run_leased(db, cfg, job).instrument(span).await
}

async fn run_leased(db: &PgPool, cfg: &Config, job: Job) -> anyhow::Result<()> {
    if job.attempts > job.max_attempts {
        // A job that keeps killing its worker is reclaimed until attempts run out.
        if fail(db, &job, "too many attempts").await? {
            give_up(
                db,
                &job,
                "the worker stopped while processing it too many times",
            )
            .await?;
        }
        return Ok(());
    }
    let work = execute(db, cfg, &job);
    tokio::pin!(work);
    let mut beat = tokio::time::interval(LEASE / 3);
    beat.tick().await;
    let result = loop {
        tokio::select! {
            result = &mut work => break result,
            _ = beat.tick() => if !heartbeat(db, &job, LEASE).await? {
                tracing::warn!("lease lost; abandoning job");
                return Ok(());
            }
        }
    };
    match result {
        Ok(Done::Completed) => {}
        Ok(Done::Pending) => {
            if !complete(db, &job).await? {
                tracing::warn!("lease lost before completion");
            }
        }
        Err(err) => {
            let error = format!("{err:#}");
            tracing::warn!(error, "job failed");
            if fail(db, &job, &error).await? && job.attempts >= job.max_attempts {
                give_up(db, &job, &error).await?;
            }
        }
    }
    Ok(())
}

/// What a handler did with its job on success.
pub enum Done {
    /// The handler completed the job itself, atomically with publishing its results.
    Completed,
    /// The worker should mark the job succeeded.
    Pending,
}

async fn execute(db: &PgPool, cfg: &Config, job: &Job) -> anyhow::Result<Done> {
    match job.kind.as_str() {
        "scan_source" => {
            let source: Uuid = serde_json::from_value(job.payload["source_id"].clone())?;
            scan::scan_source(db, cfg, source).await?;
            Ok(Done::Pending)
        }
        "extract_revision" => extract::run(db, cfg, job).await,
        "embed_revision" => embeddings::run(db, cfg, job).await,
        "analyze_revision" => analyze::run(db, cfg, job).await,
        "file_operation" => filing::run(db, cfg, job).await,
        other => anyhow::bail!("unknown job kind {other}"),
    }
}

/// Records a job's final failure where users can see it.
async fn give_up(db: &PgPool, job: &Job, error: &str) -> anyhow::Result<()> {
    match job.kind.as_str() {
        "extract_revision" => extract::give_up(db, job, error).await?,
        "file_operation" => filing::give_up(db, job, error).await?,
        _ => {}
    }
    Ok(())
}

/// Enqueues a scan for every enabled source whose last scan started over an interval ago.
async fn schedule_due_scans(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO jobs (kind, idempotency_key, payload) \
         SELECT 'scan_source', 'scan:' || s.id, jsonb_build_object('source_id', s.id) \
         FROM sources s WHERE s.enabled AND NOT EXISTS ( \
           SELECT 1 FROM scan_runs r WHERE r.source_id = s.id \
           AND r.started_at > now() - make_interval(secs => s.scan_interval_seconds)) \
         ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
         DO NOTHING",
    )
    .execute(db)
    .await?;
    Ok(())
}
