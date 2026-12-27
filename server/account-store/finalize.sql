ALTER TABLE public.account
    ALTER COLUMN legacy_oid SET NOT NULL,
    ADD CONSTRAINT account_oid_format CHECK (legacy_oid ~ '^[0-9a-f]{24}$'),
    ADD CONSTRAINT account_oid_unique UNIQUE (legacy_oid),
    ADD CONSTRAINT account_pwd_format CHECK (pwd ~ '^v1:[1-9][0-9]*:[A-Za-z0-9_-]{38,}$');
