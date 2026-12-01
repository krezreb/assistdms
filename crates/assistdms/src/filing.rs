//! Review-only filing (SPEC.md §5.5–5.8): deterministic proposals from rules and typed metadata,
//! and the executor that moves an approved inbox file into an archive folder.
//!
//! Paths are rendered here from validated fields and sanitized segment by segment; no model or
//! client ever supplies a path. The executor only runs persisted, approved operations, re-checks
//! authorization and the source bytes before writing, copies to a private temporary file,
//! verifies its SHA-256 and publishes with `link()`, which never replaces an existing file.
//! Every phase is journalled first, so a crash resumes from evidence instead of replaying.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use chrono::NaiveDate;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgConnection, PgPool};
use tracing::Instrument;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::{
    Config, analyze, audit,
    jobs::{Done, Job},
    scan::{self, FileStat},
};

const MAX_SEGMENTS: usize = 10;
const MAX_SEGMENT_CHARS: usize = 120;
/// ext4 and most others allow 255 bytes per name; leave room for " (2)"-style edits.
const MAX_SEGMENT_BYTES: usize = 200;
const MAX_PATH_CHARS: usize = 400;

// ---------------------------------------------------------------------------------------------
// Names and templates

/// Makes one path segment portable across Windows, macOS and Linux: NFC, no separators,
/// reserved or control characters, no leading dots (hidden files) or trailing dots and spaces,
/// no device names, bounded length. `None` if nothing usable remains.
pub fn sanitize_segment(raw: &str) -> Option<String> {
    let mut out = String::new();
    for c in raw.nfc() {
        match c {
            '/' | '\\' | ':' | '|' => out.push('-'),
            '<' | '>' | '"' | '?' | '*' => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut bytes = 0;
    let out: String = out
        .trim_start_matches(['.', ' '])
        .chars()
        .take(MAX_SEGMENT_CHARS)
        .take_while(|c| {
            bytes += c.len_utf8();
            bytes <= MAX_SEGMENT_BYTES
        })
        .collect();
    let out = out.trim_end_matches(['.', ' ']);
    if out.is_empty() {
        return None;
    }
    let stem = out
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    Some(if device {
        format!("_{out}")
    } else {
        out.to_owned()
    })
}

/// Placeholders a template may use besides the typed fields of [`analyze::FIELDS`].
const BUILTIN: &[&str] = &[
    "year",
    "month",
    "date",
    "document_type",
    "title",
    "original_name",
];

fn known_placeholder(name: &str) -> bool {
    BUILTIN.contains(&name) || analyze::any_field_kind(name).is_some()
}

#[derive(Debug, PartialEq)]
enum Part {
    Text(String),
    Field(String),
}

/// Parses `Finances/{year}/{issuer}/{date} - {invoice_number}` into segments of parts.
fn parse_template(template: &str) -> Result<Vec<Vec<Part>>, String> {
    let segments: Vec<&str> = template.trim().trim_matches('/').split('/').collect();
    if segments.len() > MAX_SEGMENTS {
        return Err(format!("at most {MAX_SEGMENTS} folder levels"));
    }
    let mut parsed = Vec::new();
    for seg in segments {
        let mut parts = Vec::new();
        let mut rest = seg;
        while !rest.is_empty() {
            match rest.find('{') {
                Some(0) => {
                    let end = rest.find('}').ok_or("unclosed {")?;
                    let name = rest[1..end].trim();
                    if !known_placeholder(name) {
                        return Err(format!("unknown placeholder {{{name}}}"));
                    }
                    parts.push(Part::Field(name.to_owned()));
                    rest = &rest[end + 1..];
                }
                Some(i) => {
                    parts.push(Part::Text(rest[..i].to_owned()));
                    rest = &rest[i..];
                }
                None => {
                    if rest.contains('}') {
                        return Err("unmatched }".into());
                    }
                    parts.push(Part::Text(rest.to_owned()));
                    rest = "";
                }
            }
        }
        let literal: String = parts
            .iter()
            .map(|p| match p {
                Part::Text(t) => t.as_str(),
                Part::Field(_) => "x",
            })
            .collect();
        if literal.trim().is_empty() || matches!(literal.trim(), "." | "..") {
            return Err("empty or relative folder name".into());
        }
        parsed.push(parts);
    }
    Ok(parsed)
}

/// Checks a rule template; the error says what is wrong.
pub fn validate_template(template: &str) -> Result<(), String> {
    parse_template(template).map(|_| ())
}

/// File extension to keep: the original one if it fits the type, else the canonical one.
fn extension(mime: &str, original: &str) -> &'static str {
    let allowed: &[&'static str] = match mime {
        "application/pdf" => &["pdf"],
        "image/jpeg" => &["jpg", "jpeg"],
        "image/png" => &["png"],
        "image/tiff" => &["tif", "tiff"],
        _ => &["bin"],
    };
    let ext = original
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    allowed
        .iter()
        .find(|a| **a == ext)
        .copied()
        .unwrap_or(allowed[0])
}

/// Sanitizes a client-edited relative path into segments with the right extension.
pub fn sanitize_path(path: &str, mime: &str, original: &str) -> Result<Vec<String>, String> {
    let raw: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|s| !s.trim().is_empty())
        .collect();
    if raw.is_empty() || raw.len() > MAX_SEGMENTS {
        return Err(format!("give 1 to {MAX_SEGMENTS} path segments"));
    }
    let mut segments = Vec::new();
    for seg in &raw {
        if matches!(seg.trim(), "." | "..") {
            return Err("relative segments are not allowed".into());
        }
        segments.push(sanitize_segment(seg).ok_or("a path segment is empty after cleaning")?);
    }
    let ext = extension(mime, original);
    let name = segments.pop().unwrap_or_default();
    let stem = match name.rsplit_once('.') {
        Some((stem, e)) if extension(mime, &format!("x.{e}")) == e.to_ascii_lowercase() => stem,
        _ => name.as_str(),
    };
    let mut stem = sanitize_segment(stem).ok_or("the file name is empty")?;
    // Shorten the stem until name and extension pass the segment rules unchanged.
    let name = loop {
        let name = format!("{stem}.{ext}");
        if sanitize_segment(&name).as_deref() == Some(name.as_str()) {
            break name;
        }
        stem.pop();
        stem = stem.trim_end_matches(['.', ' ']).to_owned();
        if stem.is_empty() {
            return Err("the file name is empty".into());
        }
    };
    segments.push(name);
    if segments
        .iter()
        .map(|s| s.chars().count() + 1)
        .sum::<usize>()
        > MAX_PATH_CHARS
    {
        return Err(format!(
            "the path is longer than {MAX_PATH_CHARS} characters"
        ));
    }
    Ok(segments)
}

// ---------------------------------------------------------------------------------------------
// Proposals

/// A rendered destination, before it is stored as a proposal version.
#[derive(Debug, Default, PartialEq)]
pub struct Rendered {
    pub rule_id: Option<Uuid>,
    pub rule_version: Option<i32>,
    pub dest_source_id: Option<Uuid>,
    pub segments: Option<Vec<String>>,
    pub blockers: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(FromRow)]
struct ItemContext {
    library_id: Uuid,
    revision_id: Uuid,
    document_id: Uuid,
    mime: String,
    rel_path: String,
    title: String,
    doc_type: Option<String>,
    document_date: Option<NaiveDate>,
    user_fields: Vec<String>,
}

#[derive(FromRow)]
struct RuleRow {
    id: Uuid,
    name: String,
    dest_source_id: Uuid,
    template: String,
    version: i32,
}

async fn item_context(db: &mut PgConnection, item_id: Uuid) -> sqlx::Result<Option<ItemContext>> {
    sqlx::query_as(
        "SELECT i.library_id, i.revision_id, r.document_id, r.mime, l.rel_path, d.title, \
           d.doc_type, d.document_date, d.user_fields \
         FROM inbox_items i JOIN file_locations l ON l.id = i.location_id \
         JOIN document_revisions r ON r.id = i.revision_id \
         JOIN documents d ON d.id = r.document_id WHERE i.id = $1",
    )
    .bind(item_id)
    .fetch_optional(db)
    .await
}

/// Typed field values usable in paths: confirmed values first, else suggestions whose quote
/// was found in the text. Unsupported and rejected suggestions are never used.
async fn field_values(
    db: &mut PgConnection,
    document_id: Uuid,
) -> sqlx::Result<BTreeMap<String, (Vec<String>, bool)>> {
    let rows: Vec<(String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT field, coalesce(value_text, value_date::text, value_amount::text), currency, \
           review_status = 'confirmed' FROM extracted_facts \
         WHERE document_id = $1 AND review_status <> 'rejected' \
           AND (review_status = 'confirmed' OR evidence_found) \
         ORDER BY review_status = 'confirmed' DESC, created_at DESC",
    )
    .bind(document_id)
    .fetch_all(db)
    .await?;
    // field -> (distinct candidate values, best one confirmed?)
    let mut values: BTreeMap<String, (Vec<String>, bool)> = BTreeMap::new();
    for (field, value, currency, confirmed) in rows {
        let value = match currency {
            Some(c) => format!("{value} {c}"),
            None => value,
        };
        let entry = values.entry(field).or_insert((Vec::new(), confirmed));
        if entry.1 && !confirmed {
            continue; // a confirmed value settles the field
        }
        if !entry.0.contains(&value) {
            entry.0.push(value);
        }
    }
    Ok(values)
}

/// Renders the destination for an inbox item: the first enabled rule for its type, filled
/// from metadata and facts. Missing, conflicting or colliding values block approval.
async fn render(db: &mut PgConnection, cfg: &Config, item_id: Uuid) -> anyhow::Result<Rendered> {
    render_with(db, cfg, item_id, None).await
}

/// [`render`], or with `only_rule` the result of that one rule (enabled or not), for dry runs.
pub async fn render_with(
    db: &mut PgConnection,
    cfg: &Config,
    item_id: Uuid,
    only_rule: Option<Uuid>,
) -> anyhow::Result<Rendered> {
    let mut out = Rendered::default();
    let Some(ctx) = item_context(db, item_id).await? else {
        out.blockers.push("the inbox item no longer exists".into());
        return Ok(out);
    };
    let rules: Vec<RuleRow> = sqlx::query_as(
        "SELECT id, name, dest_source_id, template, version FROM filing_rules \
         WHERE library_id = $1 AND (doc_type IS NULL OR doc_type = $2) \
           AND (($3::uuid IS NULL AND enabled) OR id = $3) \
         ORDER BY position, created_at, id",
    )
    .bind(ctx.library_id)
    .bind(&ctx.doc_type)
    .bind(only_rule)
    .fetch_all(&mut *db)
    .await?;
    let Some(rule) = rules.first() else {
        out.blockers.push(match &ctx.doc_type {
            Some(t) => format!("no enabled filing rule matches type {t}"),
            None => {
                "no filing rule matches; set the document type or add a rule for any type".into()
            }
        });
        return Ok(out);
    };
    out.rule_id = Some(rule.id);
    out.rule_version = Some(rule.version);
    out.dest_source_id = Some(rule.dest_source_id);
    out.notes.push(format!("rule \"{}\"", rule.name));
    for other in rules.iter().skip(1) {
        out.notes
            .push(format!("also matches rule \"{}\"", other.name));
    }

    let facts = field_values(db, ctx.document_id).await?;
    let file_name = ctx.rel_path.rsplit('/').next().unwrap_or(&ctx.rel_path);
    let original_stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let date_from_analysis = !ctx.user_fields.iter().any(|f| f == "document_date");
    let mut value_of = |name: &str| -> Option<String> {
        let date = |fmt: &str| ctx.document_date.map(|d| d.format(fmt).to_string());
        let value = match name {
            "year" => date("%Y"),
            "month" => date("%m"),
            "date" => date("%Y-%m-%d"),
            "document_type" => ctx.doc_type.as_ref().map(|t| {
                let t = t.replace('_', " ");
                let mut c = t.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default()
            }),
            "title" => Some(ctx.title.clone()),
            "original_name" => Some(original_stem.to_owned()),
            field => match facts.get(field) {
                Some((values, _)) if values.len() > 1 => {
                    out.blockers.push(format!(
                        "conflicting values for {field}: {}",
                        values.join(" / ")
                    ));
                    return None;
                }
                Some((values, confirmed)) => {
                    if !confirmed {
                        out.notes
                            .push(format!("{field} comes from an unconfirmed suggestion"));
                    }
                    values.first().cloned()
                }
                None => None,
            },
        };
        if value.is_some()
            && ["year", "month", "date"].contains(&name)
            && date_from_analysis
            && !out.notes.iter().any(|n| n.starts_with("the document date"))
        {
            out.notes
                .push("the document date was suggested by analysis".into());
        }
        let missing = format!("missing {name}");
        if value.is_none() && !out.blockers.contains(&missing) {
            out.blockers.push(missing);
        }
        value
    };

    let template = match parse_template(&rule.template) {
        Ok(t) => t,
        Err(e) => {
            out.blockers
                .push(format!("the rule template is invalid: {e}"));
            return Ok(out);
        }
    };
    let mut segments = Vec::new();
    let mut replaced = Vec::new();
    for parts in &template {
        let mut raw = String::new();
        for part in parts {
            match part {
                Part::Text(t) => raw.push_str(t),
                Part::Field(name) => {
                    let value = value_of(name).unwrap_or_else(|| format!("{{{name}}}"));
                    if value.contains(['/', '\\']) || value.contains("..") {
                        replaced.push(format!(
                            "{name} contained path characters; they were replaced"
                        ));
                    }
                    // A value can never add folders.
                    raw.push_str(&value.replace(['/', '\\'], "-"));
                }
            }
        }
        segments.push(raw);
    }
    out.notes.extend(replaced);
    let path = segments.join("/");
    match sanitize_path(&path, &ctx.mime, file_name) {
        Ok(segments) => out.segments = Some(segments),
        Err(e) => {
            out.blockers.push(e);
            out.dest_source_id = None;
        }
    }
    if out.segments.is_some() {
        check_destination(db, cfg, &ctx, &mut out).await?;
    }
    Ok(out)
}

/// Blocks approval when the target exists (or differs only by case), is reserved by another
/// operation, the destination is unusable, or the same bytes are already filed.
async fn check_destination(
    db: &mut PgConnection,
    cfg: &Config,
    ctx: &ItemContext,
    out: &mut Rendered,
) -> anyhow::Result<()> {
    let (Some(dest), Some(segments)) = (out.dest_source_id, &out.segments) else {
        return Ok(());
    };
    let source: Option<(String, String, String, bool, Uuid)> =
        sqlx::query_as("SELECT kind, mount, path, enabled, library_id FROM sources WHERE id = $1")
            .bind(dest)
            .fetch_optional(&mut *db)
            .await?;
    let Some((kind, mount, path, enabled, library)) = source else {
        out.blockers.push("the destination source is gone".into());
        return Ok(());
    };
    if kind != "archive" || !enabled || library != ctx.library_id {
        out.blockers
            .push("the destination must be an enabled archive source of this library".into());
        return Ok(());
    }
    let to_path = segments.join("/");
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM filing_operations WHERE to_source_id = $1 \
           AND lower(to_path) = lower($2) AND phase NOT IN ('completed', 'failed'))",
    )
    .bind(dest)
    .bind(&to_path)
    .fetch_one(&mut *db)
    .await?;
    if reserved {
        out.blockers
            .push("another approved filing targets this path".into());
    }
    let filed: Option<(String, String)> = sqlx::query_as(
        "SELECT s.name, l.rel_path FROM file_locations l JOIN sources s ON s.id = l.source_id \
         WHERE l.revision_id = $1 AND l.state = 'available' AND s.kind = 'archive' LIMIT 1",
    )
    .bind(ctx.revision_id)
    .fetch_optional(&mut *db)
    .await?;
    if let Some((source, rel)) = filed {
        out.blockers.push(format!(
            "an identical copy is already filed in {source}: {rel}"
        ));
    }
    match scan::source_root(cfg, &mount, &path) {
        Err(e) => out
            .blockers
            .push(format!("the destination is unavailable: {e}")),
        Ok(root) => {
            if let Some(problem) = target_problem(&root, segments)? {
                out.blockers.push(problem);
            }
        }
    }
    Ok(())
}

/// Why the target cannot be created, if it cannot: an existing entry with the same name (in
/// any letter case), or a file or link where a folder should be.
fn target_problem<S: AsRef<str>>(root: &Path, segments: &[S]) -> io::Result<Option<String>> {
    let mut dir = root.to_path_buf();
    let (name, folders) = segments.split_last().expect("at least one segment");
    for seg in folders {
        let seg = seg.as_ref();
        dir.push(seg);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(Some(format!("{seg} in the destination is a file or link"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let lower = name.as_ref().to_lowercase();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().to_lowercase() == lower {
            return Ok(Some(format!(
                "{} already exists in the destination folder",
                entry.file_name().to_string_lossy()
            )));
        }
    }
    Ok(None)
}

#[derive(FromRow)]
struct LatestProposal {
    origin: String,
    status: String,
    revision_id: Uuid,
    rule_id: Option<Uuid>,
    rule_version: Option<i32>,
    dest_source_id: Option<Uuid>,
    segments: Option<Vec<String>>,
    blockers: Vec<String>,
    notes: Vec<String>,
}

/// Item states in which proposals are created and refreshed.
const PROPOSABLE: &[&str] = &["discovered", "awaiting_review", "failed"];

/// Creates a new proposal version for an inbox item if the rendered destination changed.
/// A pending user edit is kept unless `force`; `force` also reconsiders rejected items.
/// Returns the id of the newest proposal version.
pub async fn propose(
    db: &PgPool,
    cfg: &Config,
    item_id: Uuid,
    actor: Option<Uuid>,
    force: bool,
) -> anyhow::Result<Option<Uuid>> {
    let mut tx = db.begin().await?;
    let state: Option<(String, Uuid)> =
        sqlx::query_as("SELECT state, revision_id FROM inbox_items WHERE id = $1 FOR UPDATE")
            .bind(item_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((state, revision_id)) = state else {
        return Ok(None);
    };
    if !(PROPOSABLE.contains(&state.as_str()) || (force && state == "rejected")) {
        return Ok(None);
    }
    let rendered = render(&mut tx, cfg, item_id).await?;
    let latest: Option<LatestProposal> = sqlx::query_as(
        "SELECT origin, status, revision_id, rule_id, rule_version, dest_source_id, segments, \
           blockers, notes FROM filing_proposals WHERE inbox_item_id = $1 \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(item_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(p) = &latest
        && p.status == "proposed"
        && p.revision_id == revision_id
    {
        let same = p.origin == "rule"
            && Rendered {
                rule_id: p.rule_id,
                rule_version: p.rule_version,
                dest_source_id: p.dest_source_id,
                segments: p.segments.clone(),
                blockers: p.blockers.clone(),
                notes: p.notes.clone(),
            } == rendered;
        if same || (p.origin == "user" && !force) {
            let id = sqlx::query_scalar(
                "SELECT id FROM filing_proposals WHERE inbox_item_id = $1 \
                 ORDER BY version DESC LIMIT 1",
            )
            .bind(item_id)
            .fetch_one(&mut *tx)
            .await?;
            if state == "discovered" {
                set_item_state(&mut tx, item_id, "awaiting_review").await?;
            }
            tx.commit().await?;
            return Ok(Some(id));
        }
    }
    let id = insert_proposal(&mut tx, item_id, revision_id, "rule", &rendered, actor).await?;
    set_item_state(&mut tx, item_id, "awaiting_review").await?;
    tx.commit().await?;
    Ok(Some(id))
}

/// Stores a new proposal version and supersedes undecided older ones.
pub async fn insert_proposal(
    tx: &mut PgConnection,
    item_id: Uuid,
    revision_id: Uuid,
    origin: &str,
    r: &Rendered,
    actor: Option<Uuid>,
) -> sqlx::Result<Uuid> {
    sqlx::query(
        "UPDATE filing_proposals SET status = 'superseded' \
         WHERE inbox_item_id = $1 AND status = 'proposed'",
    )
    .bind(item_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query_scalar(
        "INSERT INTO filing_proposals (library_id, inbox_item_id, revision_id, version, origin, \
           rule_id, rule_version, dest_source_id, segments, blockers, notes, created_by) \
         SELECT i.library_id, i.id, $2, coalesce((SELECT max(version) FROM filing_proposals \
           WHERE inbox_item_id = $1), 0) + 1, $3, $4, $5, $6, $7, $8, $9, $10 \
         FROM inbox_items i WHERE i.id = $1 RETURNING id",
    )
    .bind(item_id)
    .bind(revision_id)
    .bind(origin)
    .bind(r.rule_id)
    .bind(r.rule_version)
    .bind(r.dest_source_id)
    .bind(&r.segments)
    .bind(&r.blockers)
    .bind(&r.notes)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
}

pub async fn set_item_state(tx: &mut PgConnection, item_id: Uuid, state: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE inbox_items SET state = $2 WHERE id = $1")
        .bind(item_id)
        .bind(state)
        .execute(tx)
        .await?;
    Ok(())
}

/// Re-renders a stored proposal under current data. For rule proposals the result must be
/// identical to what the user saw; user edits are re-checked for blockers only.
pub async fn recheck(
    tx: &mut PgConnection,
    cfg: &Config,
    item_id: Uuid,
    origin: &str,
    dest_source_id: Option<Uuid>,
    segments: Option<Vec<String>>,
) -> anyhow::Result<Rendered> {
    if origin == "rule" {
        return render(tx, cfg, item_id).await;
    }
    let mut out = Rendered {
        dest_source_id,
        segments,
        ..Rendered::default()
    };
    if let Some(ctx) = item_context(tx, item_id).await? {
        check_destination(tx, cfg, &ctx, &mut out).await?;
    }
    Ok(out)
}

/// A user's own destination for an item, validated like a rendered one.
pub async fn render_user(
    tx: &mut PgConnection,
    cfg: &Config,
    item_id: Uuid,
    dest_source_id: Uuid,
    path: &str,
) -> anyhow::Result<Result<Rendered, String>> {
    let Some(ctx) = item_context(tx, item_id).await? else {
        return Ok(Err("the inbox item no longer exists".into()));
    };
    let file_name = ctx.rel_path.rsplit('/').next().unwrap_or(&ctx.rel_path);
    let segments = match sanitize_path(path, &ctx.mime, file_name) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    let mut out = Rendered {
        dest_source_id: Some(dest_source_id),
        segments: Some(segments),
        notes: vec!["destination set by a reviewer".into()],
        ..Rendered::default()
    };
    check_destination(tx, cfg, &ctx, &mut out).await?;
    Ok(Ok(out))
}

/// Worker task: proposes destinations for new inbox items and refreshes rule proposals whose
/// inputs changed (new facts, edited metadata, rule edits, collisions).
pub async fn maintain(db: &PgPool, cfg: &Config) -> anyhow::Result<()> {
    // ponytail: refreshes up to 200 items per cycle; batch by changed inputs if inboxes grow.
    let items: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM inbox_items i \
         JOIN file_locations l ON l.id = i.location_id AND l.state = 'available' \
         JOIN document_revisions r ON r.id = i.revision_id AND r.extraction_status <> 'pending' \
         WHERE i.state IN ('discovered', 'awaiting_review') ORDER BY i.created_at LIMIT 200",
    )
    .fetch_all(db)
    .await?;
    for item in items {
        propose(db, cfg, item, None, false).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Executor

#[derive(FromRow, Clone)]
pub struct Operation {
    pub id: Uuid,
    pub library_id: Uuid,
    pub kind: String,
    pub inbox_item_id: Uuid,
    pub proposal_id: Option<Uuid>,
    pub reverses: Option<Uuid>,
    pub revision_id: Uuid,
    pub sha256: Vec<u8>,
    pub size_bytes: i64,
    pub from_source_id: Uuid,
    pub from_path: String,
    pub to_source_id: Uuid,
    pub to_path: String,
    pub from_mtime_ns: Option<i64>,
    pub from_inode: Option<i64>,
    pub phase: String,
    pub approved_by: Uuid,
}

/// Why an operation stopped.
enum Stop {
    /// Nothing was published; the item goes back to review with this reason.
    Fail(String),
    /// The filesystem disagrees with the journal after publication; a person must look.
    Reconcile(String),
    /// Transient (mount down, disk full, database): retried with backoff.
    Retry(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Stop {
    fn from(e: E) -> Self {
        Stop::Retry(e.into())
    }
}

/// Queues execution of an operation, inside the approving transaction.
pub async fn enqueue(tx: &mut PgConnection, operation_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO jobs (kind, idempotency_key, payload, priority) \
         VALUES ('file_operation', 'file:' || $1, jsonb_build_object('operation_id', $1), 10) \
         ON CONFLICT (idempotency_key) WHERE state IN ('queued', 'running', 'retry_wait') \
         DO NOTHING",
    )
    .bind(operation_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// Handles a `file_operation` job (filer process only).
pub async fn run(db: &PgPool, cfg: &Config, job: &Job) -> anyhow::Result<Done> {
    let id: Uuid = serde_json::from_value(job.payload["operation_id"].clone())?;
    run_operation(db, cfg, id).await?;
    Ok(Done::Pending)
}

/// Records an operation the filer gave up on: before publication nothing moved; after it, the
/// journal and the folders need a person.
pub async fn give_up(db: &PgPool, job: &Job, error: &str) -> anyhow::Result<()> {
    let id: Uuid = serde_json::from_value(job.payload["operation_id"].clone())?;
    let Some(op) = load(db, id).await? else {
        return Ok(());
    };
    if matches!(op.phase.as_str(), "planned" | "copying" | "verified") {
        finish_failed(db, &op, error).await?;
    } else if op.phase != "completed" {
        set_phase(db, id, "needs_reconciliation", Some(error)).await?;
    }
    Ok(())
}

async fn load(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Operation>> {
    sqlx::query_as(
        "SELECT id, library_id, kind, inbox_item_id, proposal_id, reverses, revision_id, sha256, \
           size_bytes, from_source_id, from_path, to_source_id, to_path, from_mtime_ns, from_inode, \
           phase, approved_by FROM filing_operations WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
}

/// Advances one operation as far as it can go. Holds a transaction-scoped advisory lock for
/// the whole run, so two filers never work on the same operation; the lock dies with the
/// connection if the process does.
pub async fn run_operation(db: &PgPool, cfg: &Config, id: Uuid) -> anyhow::Result<()> {
    let mut lock = db.begin().await?;
    let locked: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("filing:{id}"))
            .fetch_one(&mut *lock)
            .await?;
    if !locked {
        anyhow::bail!("operation {id} is being executed by another filer");
    }
    let Some(op) = load(db, id).await? else {
        return Ok(());
    };
    let span = tracing::info_span!("filing", operation = %id, kind = %op.kind);
    match advance(db, cfg, &op).instrument(span).await {
        Ok(()) => {}
        Err(Stop::Fail(reason)) => {
            tracing::warn!(reason, "filing operation failed");
            finish_failed(db, &op, &reason).await?;
        }
        Err(Stop::Reconcile(reason)) => {
            tracing::error!(reason, "filing operation needs reconciliation");
            set_phase(db, id, "needs_reconciliation", Some(&reason)).await?;
        }
        Err(Stop::Retry(e)) => {
            sqlx::query(
                "UPDATE filing_operations SET error = $2, updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(format!("{e:#}"))
            .execute(db)
            .await?;
            return Err(e);
        }
    }
    lock.rollback().await?;
    Ok(())
}

async fn set_phase(db: &PgPool, id: Uuid, phase: &str, error: Option<&str>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE filing_operations SET phase = $2, error = $3, updated_at = now(), \
           finished_at = CASE WHEN $2 IN ('completed', 'failed') THEN now() END WHERE id = $1",
    )
    .bind(id)
    .bind(phase)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

async fn finish_failed(db: &PgPool, op: &Operation, reason: &str) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "UPDATE filing_operations SET phase = 'failed', error = $2, updated_at = now(), \
           finished_at = now() WHERE id = $1",
    )
    .bind(op.id)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    // A failed filing goes back to review; a failed undo leaves the item filed.
    let state = if op.kind == "file" { "failed" } else { "filed" };
    set_item_state(&mut tx, op.inbox_item_id, state).await?;
    audit(
        &mut *tx,
        None,
        "filing.failed",
        Some(op.library_id),
        Some(op.id),
        json!({ "kind": op.kind, "reason": reason }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(FromRow)]
struct SourceInfo {
    kind: String,
    mount: String,
    path: String,
    enabled: bool,
    filing_paused: bool,
}

async fn source_info(db: &PgPool, id: Uuid) -> sqlx::Result<Option<SourceInfo>> {
    sqlx::query_as("SELECT kind, mount, path, enabled, filing_paused FROM sources WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Everything that must still hold before the first write.
async fn authorize(
    db: &PgPool,
    op: &Operation,
    from: &SourceInfo,
    to: &SourceInfo,
) -> Result<(), Stop> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM library_members WHERE library_id = $1 AND user_id = $2",
    )
    .bind(op.library_id)
    .bind(op.approved_by)
    .fetch_optional(db)
    .await?;
    if !matches!(role.as_deref(), Some("admin" | "editor")) {
        return Err(Stop::Fail(
            "the approver may no longer file documents in this library".into(),
        ));
    }
    let (inbox, archive) = if op.kind == "file" {
        (from, to)
    } else {
        (to, from)
    };
    if inbox.kind != "inbox" || archive.kind != "archive" || !inbox.enabled || !archive.enabled {
        return Err(Stop::Fail("the inbox or destination source changed".into()));
    }
    if inbox.filing_paused {
        return Err(Stop::Fail("filing is paused for this inbox".into()));
    }
    let item: (String, Uuid) =
        sqlx::query_as("SELECT state, revision_id FROM inbox_items WHERE id = $1")
            .bind(op.inbox_item_id)
            .fetch_one(db)
            .await?;
    if item.1 != op.revision_id {
        return Err(Stop::Fail("the inbox item changed".into()));
    }
    if op.kind == "file" {
        let proposal: Option<String> =
            sqlx::query_scalar("SELECT status FROM filing_proposals WHERE id = $1")
                .bind(op.proposal_id)
                .fetch_optional(db)
                .await?;
        if proposal.as_deref() != Some("approved")
            || !matches!(item.0.as_str(), "approved" | "filing")
        {
            return Err(Stop::Fail("the approval is no longer current".into()));
        }
    } else {
        let undone: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM filing_operations WHERE reverses = $1 AND id <> $2 \
               AND phase <> 'failed')",
        )
        .bind(op.reverses)
        .bind(op.id)
        .fetch_one(db)
        .await?;
        if undone || item.0 != "filed" {
            return Err(Stop::Fail("this filing can no longer be undone".into()));
        }
    }
    let location: Option<(String, Uuid)> = sqlx::query_as(
        "SELECT state, revision_id FROM file_locations WHERE source_id = $1 AND rel_path = $2",
    )
    .bind(op.from_source_id)
    .bind(&op.from_path)
    .fetch_optional(db)
    .await?;
    if location != Some(("available".into(), op.revision_id)) {
        return Err(Stop::Fail(
            "the file is no longer where it was recorded".into(),
        ));
    }
    Ok(())
}

fn segments_of(path: &str) -> Result<Vec<&str>, Stop> {
    let segments: Vec<&str> = path.split('/').collect();
    // Defense in depth: only already-sanitized paths are ever executed.
    if segments.is_empty()
        || segments.len() > MAX_SEGMENTS
        || segments
            .iter()
            .any(|s| sanitize_segment(s).as_deref() != Some(*s))
    {
        return Err(Stop::Fail(
            "the destination path is not a safe relative path".into(),
        ));
    }
    Ok(segments)
}

/// Creates missing destination folders one level at a time, refusing links and files.
fn ensure_dir(root: &Path, folders: &[&str]) -> Result<PathBuf, Stop> {
    let mut dir = root.to_path_buf();
    for seg in folders {
        dir.push(seg);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => continue,
            Ok(_) => {
                return Err(Stop::Fail(format!(
                    "{seg} in the destination is a file or link"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        if !fs::symlink_metadata(&dir)?.is_dir() {
            return Err(Stop::Fail(format!(
                "{seg} in the destination is a file or link"
            )));
        }
    }
    if !dir.canonicalize()?.starts_with(root) {
        return Err(Stop::Fail(
            "the destination folder resolves outside its source".into(),
        ));
    }
    Ok(dir)
}

fn sha256_of(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let (mut hasher, mut buf) = (Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hasher.finalize().to_vec());
        }
        hasher.update(&buf[..n]);
    }
}

fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Copies the verified source into `temp` (which must not exist), flushes it and checks the
/// copy's hash on disk. `Ok(None)` if the source no longer has the approved bytes.
fn copy_verified(source: &Path, temp: &Path, sha: &[u8]) -> io::Result<Option<FileStat>> {
    if fs::symlink_metadata(source)?.file_type().is_symlink() {
        return Ok(None);
    }
    let mut src = File::open(source)?;
    let meta = src.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let copied = (|| -> io::Result<()> {
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            io::Write::write_all(&mut out, &buf[..n])?;
        }
        out.sync_all()?;
        Ok(())
    })();
    if let Err(e) = copied {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    let after = src.metadata()?;
    if hasher.finalize().as_slice() != sha || FileStat::of(&after) != FileStat::of(&meta) {
        fs::remove_file(temp)?;
        return Ok(None);
    }
    if let Ok(modified) = meta.modified() {
        let _ = out.set_modified(modified);
    }
    drop(out);
    if sha256_of(temp)? != sha {
        fs::remove_file(temp)?;
        return Err(io::Error::other("the copy did not verify"));
    }
    Ok(Some(FileStat::of(&meta)))
}

async fn advance(db: &PgPool, cfg: &Config, op: &Operation) -> Result<(), Stop> {
    if matches!(
        op.phase.as_str(),
        "completed" | "failed" | "needs_reconciliation"
    ) {
        return Ok(());
    }
    let (Some(from), Some(to)) = (
        source_info(db, op.from_source_id).await?,
        source_info(db, op.to_source_id).await?,
    ) else {
        return Err(Stop::Fail("a source of this operation was removed".into()));
    };
    // An unavailable mount is transient: retry later, never treat it as an empty folder.
    let from_root =
        scan::source_root(cfg, &from.mount, &from.path).map_err(|e| anyhow::anyhow!(e))?;
    let to_root = scan::source_root(cfg, &to.mount, &to.path).map_err(|e| anyhow::anyhow!(e))?;
    let to_segments = segments_of(&op.to_path)?;
    if !scan::valid_relative_path(&op.from_path) {
        return Err(Stop::Fail(
            "the source path is not a safe relative path".into(),
        ));
    }
    let source = from_root.join(&op.from_path);
    let (name, folders) = to_segments.split_last().expect("checked non-empty");
    let temp_name = format!(".assistdms-{}.part", op.id);

    let mut phase = op.phase.clone();
    if matches!(phase.as_str(), "planned" | "copying" | "verified") {
        let planned_dir = to_root.join(folders.join("/"));
        // A crash between link() and the journal leaves target and temp as one file: the
        // move already happened, so it is finished rather than re-authorized.
        let linked = match (
            fs::symlink_metadata(planned_dir.join(name)),
            fs::symlink_metadata(planned_dir.join(&temp_name)),
        ) {
            (Ok(t), Ok(p)) => same_file(&t, &p),
            _ => false,
        };
        if !linked {
            authorize(db, op, &from, &to).await?;
            if op.kind == "file" {
                let mut tx = db.begin().await?;
                set_item_state(&mut tx, op.inbox_item_id, "filing").await?;
                tx.commit().await?;
            }
        }
        let dir = ensure_dir(&to_root, folders)?;
        let (target, temp) = (dir.join(name), dir.join(&temp_name));
        if !linked {
            if let Some(problem) = target_problem(&to_root, &to_segments)? {
                let _ = fs::remove_file(&temp);
                return Err(Stop::Fail(format!("not filed: {problem}")));
            }
            let resumed_copy = phase == "verified"
                && fs::symlink_metadata(&temp).is_ok()
                && sha256_of(&temp)? == op.sha256;
            if !resumed_copy {
                set_phase(db, op.id, "copying", None).await?;
                match fs::remove_file(&temp) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
                let (src, tmp, sha) = (source.clone(), temp.clone(), op.sha256.clone());
                let copied =
                    tokio::task::spawn_blocking(move || copy_verified(&src, &tmp, &sha)).await??;
                let Some(stat) = copied else {
                    return Err(Stop::Fail(
                        "the inbox file changed since it was approved; nothing was moved".into(),
                    ));
                };
                sqlx::query(
                    "UPDATE filing_operations SET phase = 'verified', from_mtime_ns = $2, \
                       from_inode = $3, error = NULL, updated_at = now() WHERE id = $1",
                )
                .bind(op.id)
                .bind(stat.mtime_ns)
                .bind(stat.inode)
                .execute(db)
                .await?;
            }
            // link() fails if the target exists: an external writer is never overwritten.
            match fs::hard_link(&temp, &target) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&temp);
                    return Err(Stop::Fail(
                        "not filed: a file appeared at the destination meanwhile".into(),
                    ));
                }
                Err(e) => {
                    let _ = fs::remove_file(&temp);
                    return Err(Stop::Fail(format!(
                        "the destination cannot publish without risking an overwrite: {e}"
                    )));
                }
            }
        }
        if let Ok(d) = File::open(&dir) {
            let _ = d.sync_all();
        }
        let stat = FileStat::of(&fs::symlink_metadata(&target)?);
        let mut tx = db.begin().await?;
        sqlx::query(
            "UPDATE filing_operations SET phase = 'published', error = NULL, updated_at = now() \
             WHERE id = $1",
        )
        .bind(op.id)
        .execute(&mut *tx)
        .await?;
        upsert_location(&mut tx, op, stat).await?;
        tx.commit().await?;
        fs::remove_file(&temp)?;
        phase = "published".into();
    } else {
        // Resuming after publication: the published file must still be ours.
        let target = to_root.join(to_segments.join("/"));
        let ok = match fs::symlink_metadata(&target) {
            Ok(m) if m.is_file() => sha256_of(&target)? == op.sha256,
            _ => false,
        };
        if !ok {
            return Err(Stop::Reconcile(
                "the filed copy is missing or changed; check both folders before retrying".into(),
            ));
        }
        let temp = target.with_file_name(&temp_name);
        match fs::remove_file(&temp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    debug_assert!(matches!(
        phase.as_str(),
        "published" | "source_cleanup_pending"
    ));
    cleanup_source(db, op, &source).await
}

async fn upsert_location(
    tx: &mut PgConnection,
    op: &Operation,
    stat: FileStat,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO file_locations (library_id, source_id, rel_path, revision_id, size_bytes, \
           mtime_ns, inode) VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (source_id, rel_path) DO UPDATE SET revision_id = EXCLUDED.revision_id, \
           size_bytes = EXCLUDED.size_bytes, mtime_ns = EXCLUDED.mtime_ns, inode = EXCLUDED.inode, \
           state = 'available', last_seen_at = now(), missing_since = NULL",
    )
    .bind(op.library_id)
    .bind(op.to_source_id)
    .bind(&op.to_path)
    .bind(op.revision_id)
    .bind(stat.size)
    .bind(stat.mtime_ns)
    .bind(stat.inode)
    .execute(tx)
    .await?;
    Ok(())
}

/// Removes the original only if it is exactly the file that was copied; otherwise both copies
/// stay and the operation waits in `source_cleanup_pending`.
async fn cleanup_source(db: &PgPool, op: &Operation, source: &Path) -> Result<(), Stop> {
    let recorded = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
        "SELECT from_mtime_ns, from_inode FROM filing_operations WHERE id = $1",
    )
    .bind(op.id)
    .fetch_one(db)
    .await?;
    let problem = match fs::symlink_metadata(source) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None, // removed before a crash
        Err(e) => Some(format!("cannot check the original: {e}")),
        Ok(m) => {
            let stat = FileStat::of(&m);
            let unchanged = m.is_file()
                && stat.size == op.size_bytes
                && Some(stat.mtime_ns) == recorded.0
                && Some(stat.inode) == recorded.1;
            if !unchanged {
                Some("the original changed after it was copied; both copies were kept".into())
            } else {
                fs::remove_file(source)
                    .err()
                    .map(|e| format!("cannot remove the original: {e}; both copies were kept"))
            }
        }
    };
    let mut tx = db.begin().await?;
    match &problem {
        Some(p) => {
            sqlx::query(
                "UPDATE filing_operations SET phase = 'source_cleanup_pending', error = $2, \
                   updated_at = now() WHERE id = $1",
            )
            .bind(op.id)
            .bind(p)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query(
                "UPDATE file_locations SET state = 'moved' WHERE source_id = $1 AND rel_path = $2",
            )
            .bind(op.from_source_id)
            .bind(&op.from_path)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE filing_operations SET phase = 'completed', error = NULL, updated_at = now(), \
                   finished_at = now() WHERE id = $1",
            )
            .bind(op.id)
            .execute(&mut *tx)
            .await?;
        }
    }
    if op.kind == "file" {
        set_item_state(&mut tx, op.inbox_item_id, "filed").await?;
    } else if problem.is_none() {
        // Back in the inbox for review; nothing is ever re-filed automatically.
        set_item_state(&mut tx, op.inbox_item_id, "awaiting_review").await?;
        sqlx::query(
            "UPDATE filing_proposals SET status = 'superseded' WHERE inbox_item_id = $1 \
               AND status IN ('approved', 'proposed')",
        )
        .bind(op.inbox_item_id)
        .execute(&mut *tx)
        .await?;
    }
    let action = if problem.is_some() {
        "filing.cleanup_pending"
    } else {
        "filing.completed"
    };
    audit(
        &mut *tx,
        None,
        action,
        Some(op.library_id),
        Some(op.id),
        json!({ "kind": op.kind, "to_source_id": op.to_source_id }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_portable() {
        let s = |v: &str| sanitize_segment(v);
        assert_eq!(s("INV-2025/0042").as_deref(), Some("INV-2025-0042"));
        assert_eq!(s("..").as_deref(), None);
        assert_eq!(s(" ../etc ").as_deref(), Some("-etc"));
        assert_eq!(s("a:b|c<d>e\"f?g*h").as_deref(), Some("a-b-cdefgh"));
        assert_eq!(s("CON").as_deref(), Some("_CON"));
        assert_eq!(s("lpt1.pdf").as_deref(), Some("_lpt1.pdf"));
        assert_eq!(s("COM0").as_deref(), Some("COM0"));
        assert_eq!(s("name. . ").as_deref(), Some("name"));
        assert_eq!(s(".hidden").as_deref(), Some("hidden"));
        assert_eq!(s("tab\there\u{0}").as_deref(), Some("tab here"));
        // NFC: "e" + combining acute becomes one character.
        assert_eq!(s("Cafe\u{301}").as_deref(), Some("Caf\u{e9}"));
        assert!(s(&"é".repeat(300)).unwrap().len() <= MAX_SEGMENT_BYTES);
    }

    #[test]
    fn templates_and_paths() {
        assert!(validate_template("Finances/{year}/{issuer}/{date} - {invoice_number}").is_ok());
        assert!(validate_template("{unknown}").is_err());
        assert!(validate_template("a/../b").is_err());
        assert!(validate_template("a/{year").is_err());
        assert!(validate_template("a//b").is_err());
        let p = |path: &str| sanitize_path(path, "application/pdf", "scan.PDF");
        assert_eq!(
            p("Bills/2025/heating").unwrap(),
            ["Bills", "2025", "heating.pdf"]
        );
        assert_eq!(p("/Bills\\x.pdf").unwrap(), ["Bills", "x.pdf"]);
        assert!(p("../x").is_err());
        assert_eq!(p("x.exe").unwrap(), ["x.exe.pdf"]);
        let jpeg = sanitize_path("photo.jpeg", "image/jpeg", "IMG_1.JPEG").unwrap();
        assert_eq!(jpeg, ["photo.jpeg"]);
        assert_eq!(extension("image/jpeg", "IMG_1.JPEG"), "jpeg");
        assert_eq!(extension("image/tiff", "fax"), "tif");
    }
}
