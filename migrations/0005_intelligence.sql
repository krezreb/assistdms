-- Classification, typed facts with evidence, entity mentions and review (SPEC.md §5.3, §6.1,
-- §7). Model output is a suggestion until a user confirms it; user values always win.

ALTER TABLE documents
    ADD COLUMN language text CHECK (length(language) <= 50),
    ADD COLUMN summary text CHECK (length(summary) <= 2000),
    -- Metadata fields a user has set; analysis never overwrites these.
    ADD COLUMN user_fields text[] NOT NULL DEFAULT '{}';

-- One model pass over a revision.
CREATE TABLE analysis_runs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    revision_id uuid NOT NULL,
    model text NOT NULL,
    model_digest text NOT NULL,
    prompt_version integer NOT NULL,
    status text NOT NULL CHECK (status IN ('complete', 'invalid_output')),
    pages_analyzed integer NOT NULL,
    page_count integer NOT NULL,
    error text,
    output jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id) ON DELETE CASCADE
);
CREATE INDEX analysis_runs_revision ON analysis_runs (revision_id, created_at DESC);

CREATE TABLE extracted_facts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    document_id uuid NOT NULL,
    run_id uuid REFERENCES analysis_runs ON DELETE SET NULL,
    field text NOT NULL,
    -- Exactly as validated: text, a date, or a decimal amount with an ISO 4217 currency.
    value_text text,
    value_date date,
    value_amount numeric,
    currency text CHECK (currency ~ '^[A-Z]{3}$'),
    page integer,
    quote text,
    -- The quote was found on that page; otherwise the value is unsupported by evidence.
    evidence_found boolean NOT NULL DEFAULT false,
    origin text NOT NULL CHECK (origin IN ('model', 'user')),
    review_status text NOT NULL DEFAULT 'suggested'
        CHECK (review_status IN ('suggested', 'confirmed', 'rejected')),
    reviewed_by uuid REFERENCES users ON DELETE SET NULL,
    reviewed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (num_nonnulls(value_text, value_date, value_amount) = 1),
    FOREIGN KEY (document_id, library_id) REFERENCES documents (id, library_id) ON DELETE CASCADE
);
CREATE INDEX extracted_facts_document ON extracted_facts (document_id);

CREATE TABLE entities (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL REFERENCES libraries ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('person', 'organization', 'asset', 'location', 'account')),
    name text NOT NULL,
    -- Lower case, punctuation and repeated spaces removed; the matching key.
    normalized text NOT NULL,
    -- Provisional until a user confirms one of its mentions.
    status text NOT NULL DEFAULT 'provisional' CHECK (status IN ('provisional', 'confirmed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, library_id)
);
CREATE INDEX entities_match ON entities (library_id, kind, normalized);

CREATE TABLE entity_mentions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    document_id uuid NOT NULL,
    run_id uuid REFERENCES analysis_runs ON DELETE SET NULL,
    entity_id uuid,
    name text NOT NULL,
    normalized text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('person', 'organization', 'asset', 'location', 'account')),
    role text,
    page integer,
    quote text,
    evidence_found boolean NOT NULL DEFAULT false,
    -- Why the entity was suggested, e.g. 'same name as an existing entity'.
    match_reason text,
    review_status text NOT NULL DEFAULT 'suggested'
        CHECK (review_status IN ('suggested', 'confirmed', 'rejected')),
    reviewed_by uuid REFERENCES users ON DELETE SET NULL,
    reviewed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (document_id, library_id) REFERENCES documents (id, library_id) ON DELETE CASCADE,
    FOREIGN KEY (entity_id, library_id) REFERENCES entities (id, library_id)
);
CREATE INDEX entity_mentions_document ON entity_mentions (document_id);
CREATE INDEX entity_mentions_entity ON entity_mentions (entity_id);
