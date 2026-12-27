-- Executed only by the offline migration transaction, after locking public.account.
ALTER TABLE public.account
    ADD COLUMN legacy_oid varchar(24),
    DROP CONSTRAINT account_password_length;

CREATE TABLE public.account_crypto_meta (
    id smallint PRIMARY KEY CHECK (id = 1),
    schema_version integer NOT NULL,
    format_version integer NOT NULL,
    key_id integer NOT NULL CHECK (key_id > 0),
    kdf text NOT NULL,
    kdf_params jsonb NOT NULL,
    salt bytea NOT NULL CHECK (octet_length(salt) = 16),
    canary bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE public.receipt (
    receipt_id varchar(24) PRIMARY KEY CHECK (receipt_id ~ '^[0-9a-f]{24}$'),
    mailbox text,
    uidvalidity bigint CHECK (uidvalidity BETWEEN 1 AND 4294967295),
    imap_uid bigint CHECK (imap_uid BETWEEN 1 AND 4294967295),
    operation text,
    status text NOT NULL CHECK (status IN ('processing','success','failed')),
    msg text,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    expires_at timestamptz,
    CHECK (num_nonnulls(mailbox,uidvalidity,imap_uid) IN (0,3)),
    UNIQUE (mailbox,uidvalidity,imap_uid)
);
CREATE INDEX receipt_expires_at ON public.receipt(expires_at) WHERE msg IS NOT NULL;

CREATE TABLE public.auth_log (
    id uuid PRIMARY KEY,
    account_id uuid NOT NULL REFERENCES public.account(id),
    logged_at timestamptz NOT NULL DEFAULT now(),
    ip inet NOT NULL,
    spec jsonb
);
CREATE INDEX auth_log_time ON public.auth_log(logged_at);
CREATE INDEX auth_log_account ON public.auth_log(account_id,logged_at);
