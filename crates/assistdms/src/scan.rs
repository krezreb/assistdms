//! Filesystem discovery and cataloguing (SPEC.md §4.1–4.2, §5.5).
//!
//! Originals are only ever opened read-only. A scan never treats an unreadable or empty
//! source as deleted files: only complete scans count towards marking locations missing.

use std::{
    collections::HashMap,
    fs::{self, File, Metadata},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::Config;

/// Also excludes partial downloads (`.part`, `.crdownload`, ...) by their extension.
const SUPPORTED_EXTENSIONS: &[&str] = &["pdf", "jpg", "jpeg", "png", "tif", "tiff"];

/// Stat fields that decide whether a file must be hashed again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileStat {
    pub size: i64,
    pub mtime_ns: i64,
    pub inode: i64,
}

impl FileStat {
    pub fn of(m: &Metadata) -> Self {
        FileStat {
            size: m.len() as i64,
            mtime_ns: m.mtime() * 1_000_000_000 + m.mtime_nsec(),
            inode: m.ino() as i64,
        }
    }

    /// Unmodified for `settle`: producers still writing keep bumping the mtime.
    fn settled(&self, settle: Duration) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        now.as_nanos() as i64 - self.mtime_ns >= settle.as_nanos() as i64
    }
}

/// Supported type from magic bytes: (MIME type, file extension).
pub fn sniff(head: &[u8]) -> Option<(&'static str, &'static str)> {
    if head.starts_with(b"%PDF-") {
        Some(("application/pdf", "pdf"))
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "jpg"))
    } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        Some(("image/tiff", "tif"))
    } else {
        None
    }
}

pub struct Hashed {
    pub sha256: Vec<u8>,
    pub mime: &'static str,
    pub stat: FileStat,
}

#[derive(FromRow)]
pub struct Source {
    pub id: Uuid,
    pub library_id: Uuid,
    pub kind: String,
    pub mount: String,
    pub path: String,
}

pub struct Catalogued {
    pub document_id: Uuid,
    pub inbox_item_id: Option<Uuid>,
    pub new_revision: bool,
}

/// Resolves a source folder inside its configured mount, refusing escapes via `..` or symlinks.
pub fn source_root(cfg: &Config, mount: &str, path: &str) -> Result<PathBuf, String> {
    let base = cfg
        .mounts
        .get(mount)
        .ok_or_else(|| format!("mount {mount} is not configured"))?;
    let base = base
        .canonicalize()
        .map_err(|e| format!("mount {mount} is unavailable: {e}"))?;
    let root = base
        .join(path)
        .canonicalize()
        .map_err(|e| format!("source folder is unavailable: {e}"))?;
    if !root.starts_with(&base) {
        return Err("source folder resolves outside its mount".into());
    }
    if !root.is_dir() {
        return Err("source folder is not a directory".into());
    }
    Ok(root)
}

/// `a/b` style path below a mount; empty means the mount itself.
pub fn valid_relative_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(['\\', '\0']))
}

/// Opens a catalogued file read-only, refusing symlinks and paths that resolve outside the
/// source folder. Returns the file and its stat at open time.
// ponytail: check-then-open leaves a small symlink-swap window; use openat2(RESOLVE_BENEATH |
// RESOLVE_NO_SYMLINKS) if sources can be written by untrusted users.
pub fn open_original(
    cfg: &Config,
    mount: &str,
    path: &str,
    rel_path: &str,
) -> io::Result<(File, FileStat)> {
    let root = source_root(cfg, mount, path).map_err(io::Error::other)?;
    let full = root.join(rel_path);
    if !valid_relative_path(rel_path) || fs::symlink_metadata(&full)?.file_type().is_symlink() {
        return Err(io::Error::other("not a regular file inside the source"));
    }
    if !full.canonicalize()?.starts_with(&root) {
        return Err(io::Error::other("path resolves outside the source"));
    }
    let file = File::open(&full)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok((file, FileStat::of(&meta)))
}

/// Records that `rel_path` in `source` now holds the hashed bytes. Same bytes anywhere in the
/// library share one revision and document; new bytes at a known path become a new revision
/// of the document that was there.
// ponytail: a scan and an upload cataloguing identical new bytes at the same moment make one
// of them fail on the unique sha256; it is retried by the next scan.
pub async fn catalog(
    conn: &mut PgConnection,
    source: &Source,
    rel_path: &str,
    title: &str,
    file: &Hashed,
) -> sqlx::Result<Catalogued> {
    let existing: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, document_id FROM document_revisions WHERE library_id = $1 AND sha256 = $2",
    )
    .bind(source.library_id)
    .bind(&file.sha256)
    .fetch_optional(&mut *conn)
    .await?;
    let (revision_id, document_id, new_revision) = match existing {
        Some((revision_id, document_id)) => (revision_id, document_id, false),
        None => {
            let previous: Option<Uuid> = sqlx::query_scalar(
                "SELECT r.document_id FROM file_locations l \
                 JOIN document_revisions r ON r.id = l.revision_id \
                 WHERE l.source_id = $1 AND l.rel_path = $2",
            )
            .bind(source.id)
            .bind(rel_path)
            .fetch_optional(&mut *conn)
            .await?;
            let document_id =
                match previous {
                    Some(id) => id,
                    None => sqlx::query_scalar(
                        "INSERT INTO documents (library_id, title) VALUES ($1, $2) RETURNING id",
                    )
                    .bind(source.library_id)
                    .bind(title)
                    .fetch_one(&mut *conn)
                    .await?,
                };
            let revision_id: Uuid = sqlx::query_scalar(
                "INSERT INTO document_revisions (library_id, document_id, sha256, size_bytes, mime) \
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(source.library_id)
            .bind(document_id)
            .bind(&file.sha256)
            .bind(file.stat.size)
            .bind(file.mime)
            .fetch_one(&mut *conn)
            .await?;
            sqlx::query("UPDATE documents SET current_revision_id = $1 WHERE id = $2")
                .bind(revision_id)
                .bind(document_id)
                .execute(&mut *conn)
                .await?;
            crate::jobs::enqueue_extraction(&mut *conn, revision_id).await?;
            (revision_id, document_id, true)
        }
    };
    let location_id: Uuid = sqlx::query_scalar(
        "INSERT INTO file_locations (library_id, source_id, rel_path, revision_id, size_bytes, mtime_ns, inode) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (source_id, rel_path) DO UPDATE SET revision_id = EXCLUDED.revision_id, \
           size_bytes = EXCLUDED.size_bytes, mtime_ns = EXCLUDED.mtime_ns, inode = EXCLUDED.inode, \
           state = 'available', last_seen_at = now(), missing_since = NULL \
         RETURNING id",
    )
    .bind(source.library_id)
    .bind(source.id)
    .bind(rel_path)
    .bind(revision_id)
    .bind(file.stat.size)
    .bind(file.stat.mtime_ns)
    .bind(file.stat.inode)
    .fetch_one(&mut *conn)
    .await?;

    let mut inbox_item_id = None;
    if source.kind == "inbox" {
        // Changed bytes are a new intake candidate; the old one no longer describes the file.
        sqlx::query(
            "UPDATE inbox_items SET state = 'superseded' WHERE location_id = $1 \
             AND revision_id <> $2 AND state NOT IN ('filed', 'rejected', 'superseded')",
        )
        .bind(location_id)
        .bind(revision_id)
        .execute(&mut *conn)
        .await?;
        inbox_item_id = Some(
            sqlx::query_scalar(
                "INSERT INTO inbox_items (library_id, location_id, revision_id) VALUES ($1, $2, $3) \
                 ON CONFLICT (location_id, revision_id) DO UPDATE SET state = inbox_items.state \
                 RETURNING id",
            )
            .bind(source.library_id)
            .bind(location_id)
            .bind(revision_id)
            .fetch_one(&mut *conn)
            .await?,
        );
    }
    Ok(Catalogued {
        document_id,
        inbox_item_id,
        new_revision,
    })
}

/// Scans one source and records the run. Unreadable folders or files mark the run failed,
/// and failed runs never mark anything missing.
pub async fn scan_source(db: &PgPool, cfg: &Config, source_id: Uuid) -> anyhow::Result<()> {
    let source: Option<Source> = sqlx::query_as(
        "SELECT id, library_id, kind, mount, path FROM sources WHERE id = $1 AND enabled",
    )
    .bind(source_id)
    .fetch_optional(db)
    .await?;
    let Some(source) = source else {
        return Ok(()); // removed or disabled since the job was queued
    };
    // Jobs are unique per source, so a running row here belongs to a worker that died.
    sqlx::query(
        "UPDATE scan_runs SET status = 'failed', finished_at = now(), error = 'interrupted' \
         WHERE source_id = $1 AND status = 'running'",
    )
    .bind(source.id)
    .execute(db)
    .await?;
    let run_id: Uuid =
        sqlx::query_scalar("INSERT INTO scan_runs (source_id) VALUES ($1) RETURNING id")
            .bind(source.id)
            .fetch_one(db)
            .await?;

    let (mut stats, errors) = scan_files(db, cfg, &source).await?;
    if errors.is_empty() {
        let missing = mark_missing(db, cfg, &source, run_id).await?;
        stats["marked_missing"] = missing.into();
    }
    let error =
        (!errors.is_empty()).then(|| format!("{} problem(s), first: {}", errors.len(), errors[0]));
    sqlx::query(
        "UPDATE scan_runs SET finished_at = now(), stats = $2, error = $3, \
           status = CASE WHEN $3::text IS NULL THEN 'complete' ELSE 'failed' END \
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(stats)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

async fn scan_files(
    db: &PgPool,
    cfg: &Config,
    source: &Source,
) -> anyhow::Result<(Value, Vec<String>)> {
    let root = match source_root(cfg, &source.mount, &source.path) {
        Ok(root) => root,
        Err(e) => return Ok((json!({}), vec![e])),
    };
    let walked = tokio::task::spawn_blocking({
        let root = root.clone();
        move || walk(&root)
    })
    .await?;
    let mut errors = walked.errors;

    let known: HashMap<String, (Uuid, FileStat)> = sqlx::query_as::<_, (String, Uuid, i64, i64, i64)>(
        "SELECT rel_path, id, size_bytes, mtime_ns, inode FROM file_locations WHERE source_id = $1",
    )
    .bind(source.id)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|(path, id, size, mtime_ns, inode)| (path, (id, FileStat { size, mtime_ns, inode })))
    .collect();
    let available: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM file_locations WHERE source_id = $1 AND state = 'available'",
    )
    .bind(source.id)
    .fetch_one(db)
    .await?;
    // ponytail: an empty folder stands in for a mount sentinel; add a sentinel file check if
    // a share can come back empty but non-empty-looking.
    if walked.files.is_empty() && available > 0 {
        errors.push("source folder is empty; is the share mounted?".into());
        return Ok((json!({}), errors));
    }

    let (mut seen, mut new_revisions, mut pending, mut unsupported) =
        (Vec::new(), 0u32, 0u32, 0u32);
    for (rel, stat) in &walked.files {
        if let Some((id, known_stat)) = known.get(rel) {
            seen.push(*id);
            if known_stat == stat {
                continue;
            }
        }
        if !stat.settled(cfg.settle) {
            pending += 1;
            continue;
        }
        let path = root.join(rel);
        let hashed = match tokio::task::spawn_blocking(move || hash_file(&path)).await? {
            Ok(Some(hashed)) => hashed,
            Ok(None) => {
                pending += 1; // changed while reading; next scan retries
                continue;
            }
            Err(Hash::Unsupported) => {
                unsupported += 1;
                continue;
            }
            Err(Hash::Io(e)) => {
                errors.push(format!("{rel}: {e}"));
                continue;
            }
        };
        let title = rel.rsplit('/').next().unwrap_or(rel);
        let mut tx = db.begin().await?;
        let done = catalog(&mut tx, source, rel, title, &hashed).await?;
        tx.commit().await?;
        new_revisions += u32::from(done.new_revision);
    }
    sqlx::query(
        "UPDATE file_locations SET last_seen_at = now(), state = 'available', missing_since = NULL \
         WHERE id = ANY($1)",
    )
    .bind(&seen)
    .execute(db)
    .await?;
    let stats = json!({
        "files": walked.files.len(),
        "new_revisions": new_revisions,
        "pending": pending,
        "unsupported": unsupported,
        "skipped_names": walked.skipped_names,
    });
    Ok((stats, errors))
}

/// Marks locations missing once absent from this and the previous complete scan, and unseen
/// for longer than the grace period.
async fn mark_missing(
    db: &PgPool,
    cfg: &Config,
    source: &Source,
    run_id: Uuid,
) -> sqlx::Result<u64> {
    let res = sqlx::query(
        "UPDATE file_locations SET state = 'missing', missing_since = now() \
         WHERE source_id = $1 AND state = 'available' \
           AND last_seen_at < now() - make_interval(secs => $3) \
           AND last_seen_at < (SELECT started_at FROM scan_runs \
             WHERE source_id = $1 AND status = 'complete' AND id <> $2 \
             ORDER BY started_at DESC LIMIT 1)",
    )
    .bind(source.id)
    .bind(run_id)
    .bind(cfg.missing_grace.as_secs_f64())
    .execute(db)
    .await?;
    Ok(res.rows_affected())
}

struct Walk {
    files: Vec<(String, FileStat)>,
    errors: Vec<String>,
    skipped_names: u64,
}

/// Lists candidate files below `root`. Never follows symlinks; skips hidden entries.
fn walk(root: &Path) -> Walk {
    let mut walk = Walk {
        files: Vec::new(),
        errors: Vec::new(),
        skipped_names: 0,
    };
    let mut dirs = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                walk.errors.push(format!("{prefix}/: {e}"));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    walk.errors.push(format!("{prefix}/: {e}"));
                    continue;
                }
            };
            // ponytail: non-UTF-8 names are counted and skipped, not catalogued.
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                walk.skipped_names += 1;
                continue;
            };
            if name.starts_with('.') || name.starts_with("~$") {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            match fs::symlink_metadata(entry.path()) {
                Ok(meta) if meta.is_dir() => dirs.push((entry.path(), rel)),
                Ok(meta) if meta.is_file() && is_candidate(&name) => {
                    walk.files.push((rel, FileStat::of(&meta)))
                }
                Ok(_) => {} // symlinks, special files, unsupported extensions
                Err(e) => walk.errors.push(format!("{rel}: {e}")),
            }
        }
    }
    walk
}

fn is_candidate(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SUPPORTED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

enum Hash {
    Unsupported,
    Io(io::Error),
}

/// Streams SHA-256 of a regular file. `Ok(None)` if it changed while being read.
fn hash_file(path: &Path) -> Result<Option<Hashed>, Hash> {
    let before = fs::symlink_metadata(path).map_err(Hash::Io)?;
    if !before.is_file() {
        return Ok(None);
    }
    let stat = FileStat::of(&before);
    let mut file = File::open(path).map_err(Hash::Io)?;
    let (mut hasher, mut head, mut buf) = (Sha256::new(), Vec::new(), vec![0u8; 1 << 20]);
    loop {
        let n = file.read(&mut buf).map_err(Hash::Io)?;
        if n == 0 {
            break;
        }
        if head.len() < 8 {
            head.extend_from_slice(&buf[..n.min(8 - head.len())]);
        }
        hasher.update(&buf[..n]);
    }
    let opened = FileStat::of(&file.metadata().map_err(Hash::Io)?);
    let after = FileStat::of(&fs::symlink_metadata(path).map_err(Hash::Io)?);
    if opened != stat || after != stat {
        return Ok(None);
    }
    let (mime, _) = sniff(&head).ok_or(Hash::Unsupported)?;
    Ok(Some(Hashed {
        sha256: hasher.finalize().to_vec(),
        mime,
        stat,
    }))
}
