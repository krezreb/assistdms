-- Per-page text, extraction status, keyword search and editable metadata
-- (SPEC.md §5.1, §5.4, §7, §7.1, §9.1).

CREATE EXTENSION IF NOT EXISTS pg_trgm;

ALTER TABLE document_revisions
    ADD COLUMN page_count integer,
    ADD COLUMN extraction_status text NOT NULL DEFAULT 'pending'
        CHECK (extraction_status IN ('pending', 'done', 'partial', 'failed')),
    -- Why it failed; NULL unless failed.
    ADD COLUMN extraction_failure text CHECK (extraction_failure IN (
        'password', 'corrupt', 'oversize', 'unsupported', 'timeout', 'missing', 'error')),
    -- Human-readable failure or warning (e.g. pages without readable text).
    ADD COLUMN extraction_message text,
    ADD COLUMN extracted_at timestamptz;

-- ponytail: type and tags are free text until the taxonomy tables arrive with
-- classification (M4).
ALTER TABLE documents
    ADD COLUMN document_date date,
    ADD COLUMN doc_type text CHECK (length(doc_type) <= 100),
    ADD COLUMN tags text[] NOT NULL DEFAULT '{}',
    ADD COLUMN notes text CHECK (length(notes) <= 10000),
    ADD COLUMN version integer NOT NULL DEFAULT 1,
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now();
CREATE INDEX documents_title_fts ON documents USING gin (to_tsvector('english', title));

CREATE TABLE pages (
    library_id uuid NOT NULL,
    revision_id uuid NOT NULL,
    page_no integer NOT NULL CHECK (page_no >= 1),
    text text NOT NULL,
    method text NOT NULL CHECK (method IN ('native', 'ocr', 'none')),
    -- Mean Tesseract word confidence (0-100) for OCR pages.
    ocr_confidence real,
    search_vector tsvector GENERATED ALWAYS AS (to_tsvector('english', text)) STORED,
    -- Letters and digits only, upper case: identifiers match whatever punctuation or
    -- spacing the query or document uses ("INV-2025/0042" = "inv 2025 0042").
    compact text GENERATED ALWAYS AS (upper(regexp_replace(text, '[^[:alnum:]]+', '', 'g'))) STORED,
    PRIMARY KEY (revision_id, page_no),
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id) ON DELETE CASCADE
);
CREATE INDEX pages_fts ON pages USING gin (search_vector);
CREATE INDEX pages_compact_trgm ON pages USING gin (compact gin_trgm_ops);

-- Revisions catalogued before this migration still need their text.
INSERT INTO jobs (kind, idempotency_key, payload)
SELECT 'extract_revision', 'extract:' || id, jsonb_build_object('revision_id', id)
FROM document_revisions;
