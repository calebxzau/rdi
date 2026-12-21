CREATE TABLE minecraft_installation (
    path TEXT COLLATE NOCASE NOT NULL PRIMARY KEY,
    first_discovered_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
);
CREATE TABLE minecraft_scan_state (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    last_full_scan_at INTEGER NOT NULL
);
