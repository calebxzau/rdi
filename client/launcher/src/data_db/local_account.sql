CREATE TABLE local_account (
    environment TEXT NOT NULL,
    uuid TEXT NOT NULL,
    legacy_oid TEXT NOT NULL,
    qq TEXT NOT NULL,
    name TEXT,
    pwd TEXT NOT NULL,
    last_logged_time INTEGER NOT NULL,
    confirmed INTEGER NOT NULL,
    needs_password INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (environment, uuid),
    UNIQUE (environment, legacy_oid)
);

CREATE TABLE local_account_state (
    environment TEXT PRIMARY KEY NOT NULL,
    current_uuid TEXT,
    auto_login_disabled INTEGER NOT NULL,
    FOREIGN KEY (environment, current_uuid) REFERENCES local_account(environment, uuid)
);

CREATE TABLE local_account_import (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    environment TEXT NOT NULL,
    verified INTEGER NOT NULL
);
