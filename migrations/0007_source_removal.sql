-- Unregistering a source (DELETE /v1/sources/{id}) also drops filing proposals and journal
-- entries that point into it. Files on disk are never touched.
ALTER TABLE filing_proposals
    DROP CONSTRAINT filing_proposals_dest_source_id_library_id_fkey,
    ADD FOREIGN KEY (dest_source_id, library_id) REFERENCES sources (id, library_id) ON DELETE CASCADE;
ALTER TABLE filing_operations
    DROP CONSTRAINT filing_operations_from_source_id_library_id_fkey,
    DROP CONSTRAINT filing_operations_to_source_id_library_id_fkey,
    ADD FOREIGN KEY (from_source_id, library_id) REFERENCES sources (id, library_id) ON DELETE CASCADE,
    ADD FOREIGN KEY (to_source_id, library_id) REFERENCES sources (id, library_id) ON DELETE CASCADE;
