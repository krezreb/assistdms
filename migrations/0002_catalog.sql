-- Sources, scans, content-addressed revisions, locations, inbox items and the job queue
-- (SPEC.md §4, §5.5, §7, §8). Composite foreign keys keep every row inside one library.

CREATE TABLE sources (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    kind text NOT NULL CHECK (kind IN ('archive', 'inbox')),
    -- Operator-configured mount alias plus a relative path; never a raw host path.
    mount text NOT NULL,
    path text NOT NULL,
    scan_interval_seconds integer NOT NULL DEFAULT 600 CHECK (scan_interval_seconds >= 60),
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, library_id)
);

CREATE TABLE scan_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    source_id uuid NOT NULL REFERENCES sources ON DELETE CASCADE,
    status text NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'complete', 'failed')),
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    error text,
    stats jsonb NOT NULL DEFAULT '{}'
);
CREATE INDEX scan_runs_source_idx ON scan_runs (source_id, started_at DESC);

CREATE TABLE documents (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    title text NOT NULL,
    current_revision_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, library_id)
);

CREATE TABLE document_revisions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    document_id uuid NOT NULL,
    sha256 bytea NOT NULL CHECK (length(sha256) = 32),
    size_bytes bigint NOT NULL,
    mime text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (library_id, sha256),
    UNIQUE (id, library_id),
    FOREIGN KEY (document_id, library_id) REFERENCES documents (id, library_id) ON DELETE CASCADE
);

ALTER TABLE documents ADD FOREIGN KEY (current_revision_id, library_id)
    REFERENCES document_revisions (id, library_id) DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE file_locations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    source_id uuid NOT NULL,
    rel_path text NOT NULL,
    revision_id uuid NOT NULL,
    -- Last observed stat; unchanged stat means no re-hash.
    size_bytes bigint NOT NULL,
    mtime_ns bigint NOT NULL,
    inode bigint NOT NULL,
    state text NOT NULL DEFAULT 'available' CHECK (state IN ('available', 'missing')),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    missing_since timestamptz,
    UNIQUE (source_id, rel_path),
    UNIQUE (id, library_id),
    FOREIGN KEY (source_id, library_id) REFERENCES sources (id, library_id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id)
);
CREATE INDEX file_locations_revision_idx ON file_locations (revision_id);

-- One row per inbox location and exact bytes: a file enters the inbox once.
CREATE TABLE inbox_items (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    location_id uuid NOT NULL,
    revision_id uuid NOT NULL,
    state text NOT NULL DEFAULT 'discovered' CHECK (state IN (
        'discovered', 'settling', 'processing', 'awaiting_review', 'approved', 'filing',
        'filed', 'duplicate_review', 'blocked', 'failed', 'rejected', 'superseded')),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (location_id, revision_id),
    FOREIGN KEY (location_id, library_id) REFERENCES file_locations (id, library_id) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id)
);

CREATE TABLE jobs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL,
    payload jsonb NOT NULL,
    idempotency_key text NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN (
        'queued', 'running', 'succeeded', 'retry_wait', 'failed', 'cancelled')),
    priority smallint NOT NULL DEFAULT 0,
    attempts integer NOT NULL DEFAULT 0,
    max_attempts integer NOT NULL DEFAULT 5,
    run_after timestamptz NOT NULL DEFAULT now(),
    lease_token uuid,
    lease_expires_at timestamptz,
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);
-- At most one live job per idempotency key.
CREATE UNIQUE INDEX jobs_live_key ON jobs (idempotency_key)
    WHERE state IN ('queued', 'running', 'retry_wait');
CREATE INDEX jobs_claim_idx ON jobs (priority DESC, run_after)
    WHERE state IN ('queued', 'running', 'retry_wait');
