-- Review-only filing: rules, proposals and the operation journal (SPEC.md §5.5–5.10).
-- Nothing moves without an approved proposal; the filer re-checks everything before it writes.

-- Paused inboxes keep indexing and proposing but never move files.
ALTER TABLE sources ADD COLUMN filing_paused boolean NOT NULL DEFAULT false;

-- A filed or undone file leaves its old location behind as 'moved', so inbox items keep their
-- history and the scanner never reports it missing.
ALTER TABLE file_locations DROP CONSTRAINT file_locations_state_check;
ALTER TABLE file_locations ADD CONSTRAINT file_locations_state_check
    CHECK (state IN ('available', 'missing', 'moved'));

-- Ordered routing rules. The destination is an archive source of the same library; the template
-- renders folders and file name from typed metadata (extension added automatically).
CREATE TABLE filing_rules (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    position integer NOT NULL DEFAULT 0,
    -- NULL matches any document type.
    doc_type text,
    dest_source_id uuid NOT NULL,
    template text NOT NULL CHECK (length(template) BETWEEN 1 AND 500),
    enabled boolean NOT NULL DEFAULT true,
    -- Bumped on every change; an approval made under an older version is stale.
    version integer NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (dest_source_id, library_id) REFERENCES sources (id, library_id) ON DELETE CASCADE
);
CREATE INDEX filing_rules_library ON filing_rules (library_id, position);

-- Immutable proposal versions per inbox item; an edit or refresh adds a version.
CREATE TABLE filing_proposals (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    inbox_item_id uuid NOT NULL REFERENCES inbox_items ON DELETE CASCADE,
    revision_id uuid NOT NULL,
    version integer NOT NULL,
    origin text NOT NULL CHECK (origin IN ('rule', 'user')),
    rule_id uuid REFERENCES filing_rules ON DELETE SET NULL,
    rule_version integer,
    dest_source_id uuid,
    -- Sanitized relative path segments below the destination source, file name last.
    segments text[],
    -- Anything listed here prevents approval (missing fields, no rule, collision).
    blockers text[] NOT NULL DEFAULT '{}',
    -- Shown to the reviewer: matched rule, values from unconfirmed suggestions, alternatives.
    notes text[] NOT NULL DEFAULT '{}',
    status text NOT NULL DEFAULT 'proposed'
        CHECK (status IN ('proposed', 'approved', 'rejected', 'superseded')),
    created_by uuid REFERENCES users ON DELETE SET NULL,
    decided_by uuid REFERENCES users ON DELETE SET NULL,
    decided_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (inbox_item_id, version),
    CHECK ((dest_source_id IS NULL) = (segments IS NULL)),
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id),
    FOREIGN KEY (dest_source_id, library_id) REFERENCES sources (id, library_id)
);

-- Durable journal of one move (filing or undo). Intent is written before any side effect.
CREATE TABLE filing_operations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('file', 'undo')),
    inbox_item_id uuid NOT NULL REFERENCES inbox_items ON DELETE CASCADE,
    proposal_id uuid REFERENCES filing_proposals ON DELETE SET NULL,
    reverses uuid REFERENCES filing_operations,
    revision_id uuid NOT NULL,
    sha256 bytea NOT NULL,
    size_bytes bigint NOT NULL,
    from_source_id uuid NOT NULL,
    from_path text NOT NULL,
    to_source_id uuid NOT NULL,
    to_path text NOT NULL,
    -- Source stat when it was copied; cleanup removes the source only if still identical.
    from_mtime_ns bigint,
    from_inode bigint,
    phase text NOT NULL DEFAULT 'planned' CHECK (phase IN ('planned', 'copying', 'verified',
        'published', 'source_cleanup_pending', 'completed', 'needs_reconciliation', 'failed')),
    error text,
    approved_by uuid NOT NULL REFERENCES users,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id),
    FOREIGN KEY (from_source_id, library_id) REFERENCES sources (id, library_id),
    FOREIGN KEY (to_source_id, library_id) REFERENCES sources (id, library_id)
);
CREATE INDEX filing_operations_library ON filing_operations (library_id, created_at DESC);
-- One active operation per inbox item, and one per destination path (case-insensitive).
CREATE UNIQUE INDEX filing_operations_active_item ON filing_operations (inbox_item_id)
    WHERE phase NOT IN ('completed', 'failed');
CREATE UNIQUE INDEX filing_operations_reserved_target ON filing_operations (to_source_id, lower(to_path))
    WHERE phase NOT IN ('completed', 'failed');
