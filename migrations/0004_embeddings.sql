-- Chunks, embedding models and passage vectors for semantic search (SPEC.md §5.2, §7, §7.1).

CREATE EXTENSION IF NOT EXISTS vector;

-- One row per provider model and exact weights (digest). A model is built in the background,
-- then becomes active; only one is active, and old ones stay until removed for rollback.
CREATE TABLE embedding_models (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    provider text NOT NULL CHECK (provider IN ('ollama')),
    name text NOT NULL,
    digest text NOT NULL,
    dimensions integer NOT NULL CHECK (dimensions BETWEEN 1 AND 16000),
    status text NOT NULL DEFAULT 'building' CHECK (status IN ('building', 'ready', 'active', 'retired')),
    created_at timestamptz NOT NULL DEFAULT now(),
    activated_at timestamptz,
    UNIQUE (provider, name, digest)
);
CREATE UNIQUE INDEX embedding_models_one_active ON embedding_models ((true)) WHERE status = 'active';

-- Page-bounded passages. Offsets are character positions in the page text.
CREATE TABLE chunks (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    library_id uuid NOT NULL,
    revision_id uuid NOT NULL,
    page_no integer NOT NULL,
    ordinal integer NOT NULL,
    start_offset integer NOT NULL,
    end_offset integer NOT NULL,
    text text NOT NULL,
    text_hash bytea NOT NULL,
    UNIQUE (revision_id, ordinal),
    FOREIGN KEY (revision_id, page_no) REFERENCES pages (revision_id, page_no) ON DELETE CASCADE,
    FOREIGN KEY (revision_id, library_id) REFERENCES document_revisions (id, library_id) ON DELETE CASCADE
);

-- ponytail: exact (sequential) cosine search per model and library; add a per-model HNSW
-- expression index on embedding::vector(n) when corpus size makes retrieval slow (AC-15).
CREATE TABLE chunk_embeddings (
    model_id uuid NOT NULL REFERENCES embedding_models ON DELETE CASCADE,
    chunk_id uuid NOT NULL REFERENCES chunks ON DELETE CASCADE,
    library_id uuid NOT NULL,
    embedding vector NOT NULL,
    PRIMARY KEY (model_id, chunk_id)
);
CREATE INDEX chunk_embeddings_scope ON chunk_embeddings (model_id, library_id);

-- A revision is covered by a model once all its chunks are embedded (zero for no text).
CREATE TABLE revision_embeddings (
    revision_id uuid NOT NULL REFERENCES document_revisions ON DELETE CASCADE,
    model_id uuid NOT NULL REFERENCES embedding_models ON DELETE CASCADE,
    chunk_count integer NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (revision_id, model_id)
);
