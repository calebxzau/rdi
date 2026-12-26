ALTER TABLE public.account
    ALTER COLUMN legacy_oid SET NOT NULL,
    ADD CONSTRAINT account_oid_format CHECK (legacy_oid ~ '^[0-9a-f]{24}$'),
    ADD CONSTRAINT account_oid_unique UNIQUE (legacy_oid),
    ADD CONSTRAINT account_pwd_format CHECK (pwd ~ '^v1:[1-9][0-9]*:[A-Za-z0-9_-]{38,}$');

ALTER TABLE public.account OWNER TO @owner@;
ALTER TABLE public.account_crypto_meta OWNER TO @owner@;
ALTER TABLE public.receipt OWNER TO @owner@;
ALTER TABLE public.auth_log OWNER TO @owner@;

-- Role names are quoted and validated by the CLI. Keep existing FK references.
REVOKE ALL ON public.account, public.account_crypto_meta, public.auth_log, public.receipt
    FROM PUBLIC, @legacy@, @dm@, @auth@;
REVOKE ALL (id,name,pwd,qq,msid,is_slim,skin,cape,legacy_oid) ON public.account
    FROM PUBLIC, @legacy@, @dm@, @auth@;
GRANT USAGE ON SCHEMA public TO @auth@;
GRANT SELECT (id,name,legacy_oid,qq,msid,is_slim,skin,cape), REFERENCES(id)
    ON public.account TO @legacy@;
GRANT SELECT (id,name,qq,skin,is_slim), REFERENCES(id) ON public.account TO @dm@;
GRANT SELECT, INSERT, UPDATE(name,pwd,qq,msid,is_slim,skin,cape)
    ON public.account TO @auth@;
GRANT SELECT ON public.account_crypto_meta TO @auth@;
GRANT SELECT,INSERT,UPDATE ON public.receipt TO @auth@;
GRANT SELECT,INSERT,DELETE ON public.auth_log TO @auth@;
