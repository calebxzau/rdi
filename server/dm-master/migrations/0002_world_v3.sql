ALTER TABLE host
    ADD COLUMN create_request_id UUID,
    ADD COLUMN creation_sha1 TEXT,
    ADD COLUMN first_cycle_id UUID,
    ADD COLUMN first_manifest_sha1 TEXT,
    ADD COLUMN manifest_sha1 TEXT,
    ADD COLUMN upload_session_id UUID,
    ADD COLUMN upload_sha1 TEXT,
    ADD CONSTRAINT host_create_request_uniq UNIQUE (creator_id,create_request_id),
    ADD CONSTRAINT host_v3_version_valid CHECK (manifest_sha1 IS NULL OR
        (manifest_sha1 ~ '^[0-9a-f]{40}$' AND checkpoint_sequence BETWEEN 1 AND 4294967295 AND checkpoint_cycle_id IS NOT NULL));
