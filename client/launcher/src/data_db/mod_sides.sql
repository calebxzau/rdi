CREATE TABLE mod_side_test_run (
    id TEXT NOT NULL PRIMARY KEY,
    draft_id TEXT NOT NULL,
    run_number INTEGER NOT NULL,
    modpack_name TEXT NOT NULL,
    modpack_id TEXT,
    version TEXT NOT NULL,
    mc_version TEXT NOT NULL,
    loader TEXT NOT NULL,
    mods_signature TEXT NOT NULL,
    tested_at INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    UNIQUE (draft_id, run_number)
);
CREATE TABLE mod_side_history (
    run_id TEXT NOT NULL REFERENCES mod_side_test_run(id) ON DELETE CASCADE,
    platform TEXT NOT NULL,
    project_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    slug TEXT NOT NULL,
    hash TEXT NOT NULL,
    original_side TEXT,
    tested_side TEXT NOT NULL,
    source TEXT NOT NULL,
    reusable INTEGER NOT NULL CHECK (reusable IN (0, 1)),
    PRIMARY KEY (run_id, platform, project_id, file_id, hash)
);
CREATE INDEX mod_side_file ON mod_side_history(platform, project_id, file_id, hash);
CREATE INDEX mod_side_slug ON mod_side_history(platform, slug);
