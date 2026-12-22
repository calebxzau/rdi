-- Store immutable observations, never a verdict tied to a particular pack or side.
CREATE TABLE mod_bytecode_scan (
    sha1 TEXT PRIMARY KEY NOT NULL,
    scanner_version INTEGER NOT NULL,
    facts TEXT NOT NULL
);
CREATE TABLE mod_compatibility (
    sha1 TEXT NOT NULL,
    loader TEXT NOT NULL,
    mc TEXT NOT NULL,
    kind TEXT NOT NULL,
    evidence TEXT NOT NULL,
    observed_at INTEGER NOT NULL,
    PRIMARY KEY (sha1, loader, mc, kind)
);
-- Only the content-addressed shared store qualifies for this lookup.
CREATE TABLE mod_scan_file (
    digest TEXT PRIMARY KEY NOT NULL,
    bytes INTEGER NOT NULL,
    modified TEXT NOT NULL,
    sha1 TEXT NOT NULL
);
