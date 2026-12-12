CREATE TABLE host (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    name                TEXT NOT NULL,
    creator_id          UUID NOT NULL REFERENCES account(id),
    last_host_id        UUID NOT NULL REFERENCES account(id),
    modpack_id          UUID NOT NULL,
    pack_ver            TEXT NOT NULL,

    sync_chunk_revision BIGINT NOT NULL DEFAULT 0,
    baseline_complete   BOOLEAN NOT NULL DEFAULT FALSE,
    checkpoint_sequence BIGINT NOT NULL DEFAULT 0,
    checkpoint_cycle_id UUID,
    world_bytes         BIGINT NOT NULL DEFAULT 0,

    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT host_creator_modpack_uniq UNIQUE (creator_id, modpack_id),
    CONSTRAINT host_name_valid CHECK (char_length(BTRIM(name)) > 0 AND char_length(name) <= 256),
    CONSTRAINT host_pack_ver_valid CHECK (char_length(BTRIM(pack_ver)) > 0),
    CONSTRAINT host_sync_chunk_rev_nonneg CHECK (sync_chunk_revision >= 0),
    CONSTRAINT host_checkpoint_seq_nonneg CHECK (checkpoint_sequence >= 0),
    CONSTRAINT host_world_bytes_nonneg CHECK (world_bytes >= 0)
);

CREATE INDEX host_creator_idx ON host (creator_id);

-- Cleanup tasks outlive the host row.
CREATE TABLE host_cleanup (
    host_id UUID PRIMARY KEY
);

CREATE TABLE host_member (
    host_id    UUID NOT NULL REFERENCES host(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES account(id),
    role       TEXT NOT NULL,
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (host_id, account_id),
    CONSTRAINT host_member_role_valid CHECK (role IN ('OWNER', 'MEMBER'))
);

CREATE INDEX host_member_account_idx ON host_member (account_id);

CREATE TABLE host_mods (
    host_id      UUID PRIMARY KEY REFERENCES host(id) ON DELETE CASCADE,
    overall_hash TEXT NOT NULL,
    fingerprint  JSONB NOT NULL,
    updated_by   UUID NOT NULL REFERENCES account(id),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT host_mods_hash_valid CHECK (overall_hash ~ '^[0-9a-f]{40}$')
);

CREATE TABLE sync_chunk (
    host_id        UUID NOT NULL REFERENCES host(id) ON DELETE CASCADE,
    dimension_id   TEXT NOT NULL,
    chunk_x        INTEGER NOT NULL,
    chunk_z        INTEGER NOT NULL,
    owner_id       UUID NOT NULL REFERENCES account(id),
    added_revision BIGINT NOT NULL DEFAULT 0,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (host_id, dimension_id, chunk_x, chunk_z),
    CONSTRAINT sync_chunk_dim_valid CHECK (char_length(BTRIM(dimension_id)) > 0),
    CONSTRAINT sync_chunk_rev_nonneg CHECK (added_revision >= 0)
);
