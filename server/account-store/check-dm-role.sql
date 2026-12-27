-- The importer checks a named role. At startup dm-master checks its own login.
-- Both layouts need these operations, even when the owner revoked its own grants.
SELECT r.rolcanlogin
    AND has_column_privilege(r.oid, 'public.account','id','REFERENCES')
    AND has_table_privilege(r.oid, 'public.account','SELECT')
    AND has_table_privilege(r.oid, 'public.account','INSERT')
    AND (SELECT bool_and(has_column_privilege(r.oid, 'public.account', col, 'UPDATE'))
         FROM unnest(ARRAY['name','qq','pwd','msid','is_slim','skin','cape']) col)
    AND has_table_privilege(r.oid, 'public.account_crypto_meta','SELECT')
    AND has_table_privilege(r.oid, 'public.auth_log','SELECT')
    AND has_table_privilege(r.oid, 'public.auth_log','INSERT')
    AND has_table_privilege(r.oid, 'public.auth_log','DELETE')
    AND has_table_privilege(r.oid, 'public.receipt','SELECT')
    AND has_table_privilege(r.oid, 'public.receipt','INSERT')
    AND has_table_privilege(r.oid, 'public.receipt','UPDATE')
    AND (
        -- The shared login creates and retains the three auxiliary tables.
        (SELECT bool_and(relowner = r.oid) FROM pg_class WHERE oid IN (
            'public.account_crypto_meta'::regclass, 'public.auth_log'::regclass, 'public.receipt'::regclass
        ))
        OR (
            -- Separate service logins retain the original least-privilege checks.
            NOT (r.rolsuper OR r.rolcreaterole OR r.rolbypassrls)
            AND NOT EXISTS (
                SELECT 1 FROM pg_class WHERE oid IN (
                    'public.account'::regclass, 'public.account_crypto_meta'::regclass,
                    'public.auth_log'::regclass, 'public.receipt'::regclass
                ) AND pg_has_role(r.oid, relowner, 'MEMBER')
            )
            AND NOT has_table_privilege(r.oid, 'public.account','DELETE,TRUNCATE,TRIGGER')
            AND NOT has_column_privilege(r.oid, 'public.account','id','UPDATE')
            AND NOT has_column_privilege(r.oid, 'public.account','legacy_oid','UPDATE')
            AND NOT has_any_column_privilege(r.oid, 'public.account_crypto_meta','UPDATE,INSERT')
            AND NOT has_table_privilege(r.oid, 'public.account_crypto_meta','DELETE,TRUNCATE,TRIGGER')
            AND NOT has_any_column_privilege(r.oid, 'public.auth_log','UPDATE')
            AND NOT has_table_privilege(r.oid, 'public.auth_log','TRUNCATE,TRIGGER')
            AND NOT has_table_privilege(r.oid, 'public.receipt','DELETE,TRUNCATE,TRIGGER')
        )
    )
FROM pg_roles r
WHERE r.rolname = COALESCE($1::name, current_user)
