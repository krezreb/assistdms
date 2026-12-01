//! Text extraction, OCR and page previews for one revision (SPEC.md §5.1, §5.4, §13.3).
//!
//! Parsers never touch the source tree: the worker copies the original into a private scratch
//! directory, checks its hash, and runs Poppler and Tesseract there as subprocesses without a
//! shell, under `prlimit` resource limits and a wall-clock timeout. Results, the revision
//! status and job completion are published in one transaction, fenced by the job lease.

use std::{
    fs, io,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    Config, analyze, embeddings,
    jobs::{self, Done, Job},
    scan,
};

/// Pages with fewer letters and digits than this are rendered and OCRed.
const MIN_TEXT_CHARS: usize = 20;
/// Mean word confidence below this flags an OCR page as poor.
const LOW_CONFIDENCE: f32 = 50.0;
/// Long side of a page preview, in pixels.
const PREVIEW_PX: &str = "1600";
// ponytail: fixed pixel budget (A4 at 300 DPI); small pages get upscaled, huge ones downscaled.
// Use per-page sizes from pdfinfo for true 300 DPI if OCR quality on odd formats suffers.
const OCR_PX: &str = "3508";
const TOOL_TIMEOUT: Duration = Duration::from_secs(300);
const TOOL_MEMORY: u64 = 2 << 30;
const TOOL_FILE_SIZE: u64 = 1 << 30;

#[derive(FromRow)]
struct Revision {
    id: Uuid,
    mime: String,
    size_bytes: i64,
    sha256: Vec<u8>,
}

struct Page {
    text: String,
    method: &'static str,
    confidence: Option<f32>,
}

/// Why extraction stopped: a property of the file (recorded, not retried) or a transient
/// problem (retried with backoff).
enum Stop {
    Failed(&'static str, String),
    Retry(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Stop {
    fn from(err: E) -> Self {
        Stop::Retry(err.into())
    }
}

/// Handles an `extract_revision` job.
pub async fn run(db: &PgPool, cfg: &Config, job: &Job) -> anyhow::Result<Done> {
    let revision_id: Uuid = serde_json::from_value(job.payload["revision_id"].clone())?;
    let revision: Option<Revision> =
        sqlx::query_as("SELECT id, mime, size_bytes, sha256 FROM document_revisions WHERE id = $1")
            .bind(revision_id)
            .fetch_optional(db)
            .await?;
    let Some(revision) = revision else {
        return Ok(Done::Pending); // deleted since queued
    };
    let scratch = Scratch::new()?;
    let (status, failure, message, pages) = match extract(db, cfg, &revision, &scratch.0).await {
        Ok(pages) => {
            let poor = pages
                .iter()
                .filter(|p| p.method == "none" || p.confidence.is_some_and(|c| c < LOW_CONFIDENCE))
                .count();
            let message = (poor > 0).then(|| {
                format!(
                    "{poor} of {} page(s) have little or no readable text.",
                    pages.len()
                )
            });
            let status = if poor == 0 { "done" } else { "partial" };
            (status, None, message, pages)
        }
        Err(Stop::Failed(kind, message)) => ("failed", Some(kind), Some(message), Vec::new()),
        Err(Stop::Retry(err)) => return Err(err),
    };
    let previews = scratch.0.join("previews");
    let cache = cfg.cache_dir.clone();
    tokio::task::spawn_blocking(move || publish_previews(&cache, revision_id, &previews)).await??;

    let mut tx = db.begin().await?;
    if !jobs::complete(&mut *tx, job).await? {
        tracing::warn!("lease lost; extraction result discarded");
        return Ok(Done::Completed);
    }
    sqlx::query("DELETE FROM pages WHERE revision_id = $1")
        .bind(revision_id)
        .execute(&mut *tx)
        .await?;
    let numbers: Vec<i32> = (1..=pages.len() as i32).collect();
    let texts: Vec<&str> = pages.iter().map(|p| p.text.as_str()).collect();
    let methods: Vec<&str> = pages.iter().map(|p| p.method).collect();
    let confidences: Vec<Option<f32>> = pages.iter().map(|p| p.confidence).collect();
    sqlx::query(
        "INSERT INTO pages (library_id, revision_id, page_no, text, method, ocr_confidence) \
         SELECT r.library_id, r.id, p.* FROM document_revisions r, \
           unnest($2::int[], $3::text[], $4::text[], $5::real[]) AS p \
         WHERE r.id = $1",
    )
    .bind(revision_id)
    .bind(&numbers)
    .bind(&texts)
    .bind(&methods)
    .bind(&confidences)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE document_revisions SET extraction_status = $2, extraction_failure = $3, \
           extraction_message = $4, page_count = $5, extracted_at = now() WHERE id = $1",
    )
    .bind(revision_id)
    .bind(status)
    .bind(failure)
    .bind(message)
    .bind((!pages.is_empty()).then_some(pages.len() as i32))
    .execute(&mut *tx)
    .await?;
    // Old chunks and vectors went with the old pages; embed the new text.
    sqlx::query("DELETE FROM revision_embeddings WHERE revision_id = $1")
        .bind(revision_id)
        .execute(&mut *tx)
        .await?;
    if status != "failed" {
        embeddings::enqueue_revision(&mut *tx, revision_id).await?;
        if cfg.ollama_url.is_some() && cfg.chat_model.is_some() {
            analyze::enqueue(&mut *tx, revision_id).await?;
        }
    }
    tx.commit().await?;
    Ok(Done::Completed)
}

/// Records that extraction kept failing for reasons outside the file (retries exhausted).
pub async fn give_up(db: &PgPool, job: &Job, error: &str) -> anyhow::Result<()> {
    let revision_id: Uuid = serde_json::from_value(job.payload["revision_id"].clone())?;
    sqlx::query(
        "UPDATE document_revisions SET extraction_status = 'failed', extraction_failure = 'error', \
           extraction_message = left($2, 500), extracted_at = now() WHERE id = $1",
    )
    .bind(revision_id)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

/// Where the worker stores the JPEG preview of a page.
pub fn preview_path(cfg: &Config, revision_id: Uuid, page: u32) -> PathBuf {
    cfg.cache_dir
        .join("previews")
        .join(revision_id.to_string())
        .join(format!("{page}.jpg"))
}

async fn extract(
    db: &PgPool,
    cfg: &Config,
    revision: &Revision,
    scratch: &Path,
) -> Result<Vec<Page>, Stop> {
    if revision.size_bytes as u64 > cfg.max_file_bytes {
        let limit = cfg.max_file_bytes >> 20;
        return Err(Stop::Failed(
            "oversize",
            format!("The file is larger than {limit} MiB."),
        ));
    }
    let input = scratch.join("input");
    copy_original(db, cfg, revision, &input).await?;
    match revision.mime.as_str() {
        "application/pdf" => pdf_pages(cfg, scratch, &input).await,
        "image/tiff" => {
            // Multipage TIFF becomes a PDF of its frames, then takes the scanned-PDF path.
            let pdf = scratch.join("frames.pdf");
            let out = tool(
                "tiff2pdf",
                &["-o".as_ref(), pdf.as_ref(), input.as_ref()],
                scratch,
            )
            .await?;
            if !out.status.success() {
                return Err(Stop::Failed("corrupt", first_line("TIFF", &out)));
            }
            pdf_pages(cfg, scratch, &pdf).await
        }
        // ponytail: EXIF orientation is ignored, so sideways phone photos OCR poorly; rotate
        // from EXIF before OCR if that shows up in practice.
        "image/jpeg" | "image/png" => Ok(vec![ocr(scratch, &input).await?]),
        other => Err(Stop::Failed(
            "unsupported",
            format!("{other} is not supported."),
        )),
    }
}

/// Copies the first available location whose bytes still match the revision hash.
async fn copy_original(
    db: &PgPool,
    cfg: &Config,
    revision: &Revision,
    dest: &Path,
) -> Result<(), Stop> {
    let locations: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT s.mount, s.path, l.rel_path FROM file_locations l \
         JOIN sources s ON s.id = l.source_id \
         WHERE l.revision_id = $1 AND l.state = 'available' AND s.enabled \
         ORDER BY l.last_seen_at DESC",
    )
    .bind(revision.id)
    .fetch_all(db)
    .await?;
    let mut problem = "No copy of the original is available.".to_owned();
    for (mount, path, rel_path) in locations {
        let (cfg, dest, sha) = (cfg.clone(), dest.to_owned(), revision.sha256.clone());
        let copied = tokio::task::spawn_blocking(move || -> io::Result<bool> {
            let (mut file, _) = scan::open_original(&cfg, &mount, &path, &rel_path)?;
            let mut out = fs::File::create(&dest)?;
            let mut hashing = HashingWriter(&mut out, Sha256::new());
            io::copy(&mut file, &mut hashing)?;
            Ok(hashing.1.finalize().as_slice() == sha.as_slice())
        })
        .await?;
        match copied {
            Ok(true) => return Ok(()),
            Ok(false) => problem = "The original changed since it was scanned.".into(),
            Err(e) => problem = format!("The original cannot be read: {e}"),
        }
    }
    Err(Stop::Failed("missing", problem))
}

struct HashingWriter<'a>(&'a mut fs::File, Sha256);

impl io::Write for HashingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

async fn pdf_pages(cfg: &Config, scratch: &Path, pdf: &Path) -> Result<Vec<Page>, Stop> {
    let info = tool("pdfinfo", &[pdf.as_ref()], scratch).await?;
    if !info.status.success() {
        if String::from_utf8_lossy(&info.stderr)
            .to_lowercase()
            .contains("password")
        {
            return Err(Stop::Failed(
                "password",
                "The PDF is password-protected.".into(),
            ));
        }
        return Err(Stop::Failed("corrupt", first_line("PDF", &info)));
    }
    let count: u32 = String::from_utf8_lossy(&info.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("Pages:"))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0);
    if count == 0 {
        return Err(Stop::Failed("corrupt", "The PDF has no pages.".into()));
    }
    if count > cfg.max_pages {
        let limit = cfg.max_pages;
        return Err(Stop::Failed(
            "oversize",
            format!("The document has {count} pages; the limit is {limit}."),
        ));
    }

    let text_file = scratch.join("text.txt");
    let out = tool(
        "pdftotext",
        &[
            "-enc".as_ref(),
            "UTF-8".as_ref(),
            pdf.as_ref(),
            text_file.as_ref(),
        ],
        scratch,
    )
    .await?;
    if !out.status.success() {
        return Err(Stop::Failed("corrupt", first_line("PDF", &out)));
    }
    let text = fs::read_to_string(&text_file).unwrap_or_default();
    // pdftotext ends every page with a form feed.
    let mut native: Vec<&str> = text.split('\x0c').take(count as usize).collect();
    native.resize(count as usize, "");

    fs::create_dir(scratch.join("previews"))?;
    let prefix = scratch.join("previews/p");
    let out = tool(
        "pdftoppm",
        &[
            "-scale-to".as_ref(),
            PREVIEW_PX.as_ref(),
            "-jpeg".as_ref(),
            "-jpegopt".as_ref(),
            "quality=75".as_ref(),
            pdf.as_ref(),
            prefix.as_ref(),
        ],
        scratch,
    )
    .await?;
    if !out.status.success() {
        return Err(Stop::Failed("corrupt", first_line("PDF", &out)));
    }

    // ponytail: OCR decision is per page; a page with both a text layer and a scanned region
    // keeps only its text layer. Region-level merging needs word boxes from both sources.
    let mut pages = Vec::with_capacity(native.len());
    for (i, text) in native.into_iter().enumerate() {
        if meaningful(text) {
            pages.push(Page {
                text: clean(text),
                method: "native",
                confidence: None,
            });
            continue;
        }
        let n = (i + 1).to_string();
        let image = scratch.join("page");
        let out = tool(
            "pdftoppm",
            &[
                "-f".as_ref(),
                n.as_ref(),
                "-l".as_ref(),
                n.as_ref(),
                "-singlefile".as_ref(),
                "-scale-to".as_ref(),
                OCR_PX.as_ref(),
                "-gray".as_ref(),
                "-png".as_ref(),
                pdf.as_ref(),
                image.as_ref(),
            ],
            scratch,
        )
        .await?;
        if !out.status.success() {
            return Err(Stop::Failed("corrupt", first_line("PDF", &out)));
        }
        pages.push(ocr(scratch, &scratch.join("page.png")).await?);
    }
    Ok(pages)
}

/// OCRs one image with Tesseract (English), returning text and mean word confidence.
async fn ocr(scratch: &Path, image: &Path) -> Result<Page, Stop> {
    let base = scratch.join("ocr");
    let out = tool(
        "tesseract",
        &[
            image.as_ref(),
            base.as_ref(),
            "-l".as_ref(),
            "eng".as_ref(),
            "--psm".as_ref(),
            "1".as_ref(),
            "txt".as_ref(),
            "tsv".as_ref(),
        ],
        scratch,
    )
    .await?;
    if !out.status.success() {
        return Err(Stop::Failed("corrupt", first_line("image", &out)));
    }
    let text = clean(&fs::read_to_string(base.with_extension("txt")).unwrap_or_default());
    // TSV columns: level page block par line word left top width height conf text
    let confidences: Vec<f32> = fs::read_to_string(base.with_extension("tsv"))
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            let conf: f32 = cols.get(10)?.parse().ok()?;
            (conf >= 0.0 && !cols.get(11)?.trim().is_empty()).then_some(conf)
        })
        .collect();
    let confidence = (!confidences.is_empty())
        .then(|| confidences.iter().sum::<f32>() / confidences.len() as f32);
    let method = if meaningful(&text) { "ocr" } else { "none" };
    Ok(Page {
        text,
        method,
        confidence,
    })
}

/// Runs a parser with resource limits, no shell, a minimal environment and a timeout.
async fn tool(program: &str, args: &[&std::ffi::OsStr], scratch: &Path) -> Result<Output, Stop> {
    let child = tokio::process::Command::new("prlimit")
        .arg(format!("--as={TOOL_MEMORY}"))
        .arg(format!("--cpu={}", TOOL_TIMEOUT.as_secs()))
        .arg(format!("--fsize={TOOL_FILE_SIZE}"))
        .arg("--core=0")
        .arg("--")
        .arg(program)
        .args(args)
        .current_dir(scratch)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", scratch)
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot run {program}: {e}"))?;
    let out = match tokio::time::timeout(TOOL_TIMEOUT, child.wait_with_output()).await {
        Ok(out) => out?,
        Err(_) => {
            let secs = TOOL_TIMEOUT.as_secs();
            return Err(Stop::Failed(
                "timeout",
                format!("{program} took longer than {secs} seconds."),
            ));
        }
    };
    match out.status.signal() {
        // SIGKILL, SIGXCPU: CPU limit. SIGSEGV/SIGABRT also follow allocation failures under
        // the memory limit, so a crash is reported as a resource problem, not corruption.
        Some(_) => Err(Stop::Failed(
            "oversize",
            format!("{program} exceeded its memory or time limits."),
        )),
        None => Ok(out),
    }
}

fn first_line(what: &str, out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let line: String = line.chars().take(200).collect();
    format!("The {what} cannot be read: {line}")
}

fn meaningful(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphanumeric()).count() >= MIN_TEXT_CHARS
}

/// Trims and drops NUL and form feeds, which PostgreSQL text and the UI do not want.
fn clean(text: &str) -> String {
    text.replace(['\0', '\x0c'], "").trim().to_owned()
}

/// Replaces the cached previews of a revision with those rendered in `rendered` (if any).
fn publish_previews(cache: &Path, revision_id: Uuid, rendered: &Path) -> io::Result<()> {
    let root = cache.join("previews");
    fs::create_dir_all(&root)?;
    let target = root.join(revision_id.to_string());
    let staged = root.join(format!(".{revision_id}-{}", Uuid::new_v4()));
    if rendered.is_dir() {
        fs::create_dir(&staged)?;
        for entry in fs::read_dir(rendered)? {
            let entry = entry?;
            let name = entry.file_name();
            // pdftoppm names pages p-1.jpg, p-01.jpg or p-001.jpg depending on the count.
            let page = name.to_str().and_then(|n| {
                n.strip_prefix("p-")?
                    .strip_suffix(".jpg")?
                    .parse::<u32>()
                    .ok()
            });
            if let Some(page) = page {
                fs::copy(entry.path(), staged.join(format!("{page}.jpg")))?;
            }
        }
    }
    match fs::remove_dir_all(&target) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if rendered.is_dir() {
        fs::rename(&staged, &target)?;
    }
    Ok(())
}

/// Private working directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("assistdms-job-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
