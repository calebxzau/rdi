CREATE TABLE modpack (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    owner_id    UUID REFERENCES account(id),
    name        TEXT NOT NULL,
    summary     TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    icon_url    TEXT,
    source_url  TEXT,
    open_contributions BOOLEAN NOT NULL DEFAULT TRUE,
    status      TEXT NOT NULL DEFAULT 'unpublished',

    CONSTRAINT modpack_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_icon_url_not_blank CHECK (icon_url IS NULL OR char_length(BTRIM(icon_url)) > 0),
    CONSTRAINT modpack_source_url_not_blank CHECK (source_url IS NULL OR char_length(BTRIM(source_url)) > 0),
    CONSTRAINT modpack_status_valid CHECK (status IN ('unpublished', 'listed', 'unlisted')),
    CONSTRAINT modpack_owner_status CHECK ((status = 'unpublished') = (owner_id IS NULL))
);

CREATE INDEX idx_modpack_owner ON modpack (owner_id) WHERE owner_id IS NOT NULL;
CREATE UNIQUE INDEX uq_modpack_name ON modpack (lower(btrim(name))) WHERE owner_id IS NOT NULL;
CREATE INDEX idx_modpack_listed ON modpack (id DESC) WHERE status = 'listed';

CREATE TABLE modpack_category (
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    category   TEXT NOT NULL,

    PRIMARY KEY (modpack_id, category),
    CONSTRAINT modpack_category_not_blank CHECK (char_length(BTRIM(category)) > 0)
);

CREATE INDEX idx_modpack_category_cat ON modpack_category (category, modpack_id);

CREATE TABLE modpack_gallery (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    modpack_id  UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    url         TEXT NOT NULL,
    title       TEXT,
    description TEXT,
    featured    BOOLEAN NOT NULL DEFAULT FALSE,
    ordering    INT NOT NULL DEFAULT 0,

    CONSTRAINT modpack_gallery_url_not_blank CHECK (char_length(BTRIM(url)) > 0)
);

CREATE INDEX idx_modpack_gallery_modpack ON modpack_gallery (modpack_id, ordering, id);
CREATE UNIQUE INDEX uq_modpack_gallery_featured ON modpack_gallery (modpack_id) WHERE featured;

CREATE TABLE modpack_maintainer (
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE CASCADE,
    account_id UUID NOT NULL REFERENCES account(id) ON DELETE CASCADE,

    PRIMARY KEY (modpack_id, account_id)
);

CREATE INDEX idx_modpack_maintainer_account ON modpack_maintainer (account_id);

CREATE TABLE modpack_stats (
    modpack_id    UUID PRIMARY KEY REFERENCES modpack(id) ON DELETE CASCADE,
    play_count    BIGINT NOT NULL DEFAULT 0 CHECK (play_count >= 0),
    play_time_sec BIGINT NOT NULL DEFAULT 0 CHECK (play_time_sec >= 0)
);

CREATE INDEX idx_modpack_stats_popular ON modpack_stats (play_time_sec DESC, play_count DESC);




CREATE TABLE modpack_content_snapshot (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    item_count INT NOT NULL DEFAULT 0 CHECK (item_count >= 0),
    total_size BIGINT NOT NULL DEFAULT 0 CHECK (total_size >= 0)
);

CREATE TABLE modpack_content_item (
    snapshot_id UUID NOT NULL REFERENCES modpack_content_snapshot(id) ON DELETE CASCADE,
    platform    TEXT NOT NULL,
    type        TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    file_id     TEXT NOT NULL,
    slug        TEXT NOT NULL,
    hash        TEXT NOT NULL,
    file_size   BIGINT NOT NULL CHECK (file_size >= 0),
    required    BOOLEAN NOT NULL DEFAULT TRUE,
    target_path TEXT,

    PRIMARY KEY (snapshot_id, platform, project_id, file_id),
    CONSTRAINT modpack_content_platform_valid CHECK (platform IN ('curseforge', 'modrinth', 'github')),
    CONSTRAINT modpack_content_type_valid CHECK (type IN ('mod', 'respack', 'shaderpack')),
    CONSTRAINT modpack_content_ids_not_blank CHECK (
        char_length(BTRIM(project_id)) > 0 AND
        char_length(BTRIM(file_id)) > 0 AND
        char_length(BTRIM(slug)) > 0
    ),
    CONSTRAINT modpack_content_target_path_not_blank CHECK (
        target_path IS NULL OR char_length(BTRIM(target_path)) > 0
    ),

    CONSTRAINT modpack_content_github_identity CHECK (
        platform <> 'github' OR (
            project_id ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$' AND
            file_id ~ '^[^/\s]+/[^/\s]+$'
        )
    ),

    CONSTRAINT modpack_content_hash_format CHECK (
        (platform = 'curseforge' AND CASE WHEN hash ~ '^[0-9]{1,10}$' THEN hash::bigint <= 4294967295 ELSE FALSE END) OR
        (platform = 'modrinth'   AND hash ~ '^[0-9a-f]{40}$') OR
        (platform = 'github'     AND hash ~ '^[0-9a-f]{64}$')
    )
);

CREATE TABLE modpack_blob (
    sha1        BYTEA PRIMARY KEY CHECK (octet_length(sha1) = 20),
    raw_size    BIGINT NOT NULL CHECK (raw_size >= 0),
    content_size BIGINT NOT NULL CHECK (content_size >= 0),
    stored_size BIGINT NOT NULL CHECK (stored_size >= 0),
    codec       SMALLINT NOT NULL CHECK (codec IN (0, 1, 2)),
    zip_profile SMALLINT CHECK (zip_profile = 1),
    base_sha1   BYTEA REFERENCES modpack_blob(sha1) ON DELETE RESTRICT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    trashed_at  TIMESTAMPTZ,
    CHECK ((codec = 2) = (base_sha1 IS NOT NULL)),
    CHECK (zip_profile IS NULL OR codec IN (1, 2)),
    CHECK (zip_profile IS NOT NULL OR content_size = raw_size),
    CHECK (base_sha1 IS NULL OR base_sha1 <> sha1)
);

CREATE INDEX idx_modpack_blob_created_at ON modpack_blob (created_at) WHERE trashed_at IS NULL;
CREATE INDEX idx_modpack_blob_trashed_at ON modpack_blob (trashed_at) WHERE trashed_at IS NOT NULL;
CREATE INDEX idx_modpack_blob_base ON modpack_blob (base_sha1) WHERE base_sha1 IS NOT NULL;

CREATE TABLE modpack_file_manifest (
    id             UUID PRIMARY KEY DEFAULT uuidv7(),
    file_count     INT NOT NULL DEFAULT 0 CHECK (file_count BETWEEN 0 AND 50000),
    total_raw_size BIGINT NOT NULL DEFAULT 0 CHECK (total_raw_size >= 0),
    manifest_sha1  BYTEA NOT NULL CHECK (octet_length(manifest_sha1) = 20)
);

CREATE TABLE modpack_file_entry (
    manifest_id UUID NOT NULL REFERENCES modpack_file_manifest(id) ON DELETE CASCADE,
    path        TEXT NOT NULL CHECK (char_length(BTRIM(path)) > 0),
    blob_sha1   BYTEA NOT NULL REFERENCES modpack_blob(sha1),
    policy      SMALLINT NOT NULL DEFAULT 0 CHECK (policy IN (0, 1)),

    PRIMARY KEY (manifest_id, path)
);

CREATE INDEX idx_modpack_file_entry_blob ON modpack_file_entry (blob_sha1);



CREATE TABLE modpack_version (
    id         UUID PRIMARY KEY DEFAULT uuidv7(),
    modpack_id UUID NOT NULL REFERENCES modpack(id) ON DELETE RESTRICT,
    uploader_id UUID REFERENCES account(id),
    published_at TIMESTAMPTZ,
    name       TEXT NOT NULL,
    mc_version TEXT NOT NULL,
    loader     TEXT NOT NULL,
    changelog  TEXT NOT NULL DEFAULT '',

    CONSTRAINT modpack_version_first_publication CHECK ((published_at IS NULL) = (uploader_id IS NULL)),
    CONSTRAINT modpack_version_name_not_blank CHECK (char_length(BTRIM(name)) > 0),
    CONSTRAINT modpack_version_runtime_valid CHECK (mc_version = '1.21.1' AND loader = 'neoforge')
);

CREATE UNIQUE INDEX uq_modpack_version_name ON modpack_version (modpack_id, lower(btrim(name)));
CREATE INDEX idx_modpack_version_published ON modpack_version (modpack_id, published_at DESC, id DESC)
    WHERE published_at IS NOT NULL;

CREATE UNIQUE INDEX uq_modpack_version_modpack ON modpack_version (modpack_id, id DESC);
CREATE INDEX idx_modpack_version_filter ON modpack_version (mc_version, loader, modpack_id);

CREATE TABLE modpack_rev (
    version_id          UUID NOT NULL REFERENCES modpack_version(id) ON DELETE RESTRICT,
    id                  INT NOT NULL CHECK (id > 0),
    publication_id      UUID NOT NULL UNIQUE,
    request_sha256      BYTEA NOT NULL CHECK (octet_length(request_sha256) = 32),
    payload_sha256      BYTEA NOT NULL CHECK (octet_length(payload_sha256) = 32),
    initial_status      TEXT CHECK (initial_status IN ('listed', 'unlisted')),
    uploader_id         UUID NOT NULL REFERENCES account(id),
    note                TEXT NOT NULL DEFAULT '',
    loader_version      TEXT NOT NULL,
    content_snapshot_id UUID REFERENCES modpack_content_snapshot(id),
    file_manifest_id    UUID REFERENCES modpack_file_manifest(id),
    status              TEXT NOT NULL DEFAULT 'building',
    fail_reason         TEXT,
    failed_at           TIMESTAMPTZ,
    purged_at           TIMESTAMPTZ,
    purged_by           UUID REFERENCES account(id),
    parent_version_id   UUID,
    parent_rev_id       INT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    PRIMARY KEY (version_id, id),
    CONSTRAINT modpack_rev_loader_version_not_blank CHECK (char_length(BTRIM(loader_version)) > 0),
    CONSTRAINT modpack_rev_status_valid CHECK (status IN ('building', 'ready', 'failed', 'yanked', 'blocked', 'purged')),
    CONSTRAINT modpack_rev_purge_valid CHECK (
        (status = 'purged' AND purged_at IS NOT NULL AND purged_by IS NOT NULL)
        OR
        (status <> 'purged' AND purged_at IS NULL AND purged_by IS NULL)
    ),
    CONSTRAINT modpack_rev_content_refs CHECK (
        (status <> 'purged' AND content_snapshot_id IS NOT NULL AND file_manifest_id IS NOT NULL)
        OR
        (status IN ('failed', 'purged') AND content_snapshot_id IS NULL AND file_manifest_id IS NULL)
    ),
    CONSTRAINT modpack_rev_failure_valid CHECK (
        (status = 'failed' AND failed_at IS NOT NULL AND fail_reason IS NOT NULL AND BTRIM(fail_reason) <> '')
        OR
        (status <> 'failed' AND failed_at IS NULL AND fail_reason IS NULL)
    ),
    CONSTRAINT modpack_rev_parent_pair CHECK ((parent_version_id IS NULL) = (parent_rev_id IS NULL)),
    CONSTRAINT modpack_rev_parent_version CHECK (parent_version_id IS NULL OR parent_version_id = version_id),
    CONSTRAINT modpack_rev_parent_fk FOREIGN KEY (parent_version_id, parent_rev_id)
        REFERENCES modpack_rev(version_id, id) ON DELETE SET NULL
);

CREATE UNIQUE INDEX uq_modpack_rev_building ON modpack_rev (version_id) WHERE status = 'building';
CREATE INDEX idx_modpack_rev_ready ON modpack_rev (version_id, id DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_created ON modpack_rev (created_at DESC) WHERE status = 'ready';
CREATE INDEX idx_modpack_rev_content_snapshot ON modpack_rev (content_snapshot_id);
CREATE INDEX idx_modpack_rev_failed_cleanup ON modpack_rev (failed_at)
    WHERE status = 'failed' AND file_manifest_id IS NOT NULL;
CREATE INDEX idx_modpack_rev_file_manifest ON modpack_rev (file_manifest_id);

-- The receipt outlives the upload session, including failures and purges.
CREATE TABLE modpack_upload_session (
    publication_id   UUID PRIMARY KEY DEFAULT uuidv7(),
    uploader_id      UUID NOT NULL REFERENCES account(id),
    request_sha256   BYTEA NOT NULL CHECK (octet_length(request_sha256) = 32),
    last_activity_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    approved_by      UUID REFERENCES account(id),
    approved_at      TIMESTAMPTZ,
    approved_bytes   BIGINT CHECK (approved_bytes > 1073741824),
    submitted_at     TIMESTAMPTZ,
    CHECK (num_nonnulls(approved_by, approved_at, approved_bytes) IN (0, 3))
);

CREATE INDEX idx_modpack_upload_expiry ON modpack_upload_session (last_activity_at)
    WHERE submitted_at IS NULL;

CREATE TABLE modpack_upload_blob (
    publication_id UUID NOT NULL REFERENCES modpack_upload_session(publication_id) ON DELETE CASCADE,
    sha1           BYTEA NOT NULL CHECK (octet_length(sha1) = 20),
    raw_size       BIGINT NOT NULL CHECK (raw_size >= 0),
    received_size  BIGINT NOT NULL DEFAULT 0 CHECK (received_size >= 0),
    wire_size      BIGINT,
    zip_profile    SMALLINT CHECK (zip_profile = 1),
    blob_sha1      BYTEA REFERENCES modpack_blob(sha1) ON DELETE RESTRICT,
    PRIMARY KEY (publication_id, sha1),
    CHECK (blob_sha1 IS NULL OR blob_sha1 = sha1),
    CHECK (CASE WHEN wire_size IS NULL THEN received_size = 0 ELSE wire_size >= received_size END)
);

CREATE INDEX idx_modpack_upload_blob ON modpack_upload_blob (blob_sha1)
    WHERE blob_sha1 IS NOT NULL;
