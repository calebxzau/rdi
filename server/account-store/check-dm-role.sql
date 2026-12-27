-- The importer checks a named role. At startup dm-master checks its own login.
SELECT r.rolcanlogin AND NOT (r.rolsuper OR r.rolcreaterole OR r.rolbypassrls)
    AND NOT EXISTS (
        SELECT 1 FROM pg_class WHERE oid IN (
            'public.account'::regclass, 'public.account_crypto_meta'::regclass,
            'public.auth_log'::regclass, 'public.receipt'::regclass
        ) AND pg_has_role(r.oid, relowner, 'MEMBER')
    )
    AND has_column_privilege(r.oid, 'public.account','id','REFERENCES')
    AND has_table_privilege(r.oid, 'public.account','SELECT')
    AND has_table_privilege(r.oid, 'public.account','INSERT')
    AND NOT has_table_privilege(r.oid, 'public.account','DELETE,TRUNCATE,TRIGGER')
    AND NOT has_column_privilege(r.oid, 'public.account','id','UPDATE')
    AND NOT has_column_privilege(r.oid, 'public.account','legacy_oid','UPDATE')
    AND (SELECT bool_and(has_column_privilege(r.oid, 'public.account', col, 'UPDATE'))
         FROM unnest(ARRAY['name','qq','pwd','msid','is_slim','skin','cape']) col)
    AND has_table_privilege(r.oid, 'public.account_crypto_meta','SELECT')
    AND NOT has_any_column_privilege(r.oid, 'public.account_crypto_meta','UPDATE,INSERT')
    AND NOT has_table_privilege(r.oid, 'public.account_crypto_meta','DELETE,TRUNCATE,TRIGGER')
    AND has_table_privilege(r.oid, 'public.auth_log','SELECT')
    AND has_table_privilege(r.oid, 'public.auth_log','INSERT')
    AND has_table_privilege(r.oid, 'public.auth_log','DELETE')
    AND NOT has_any_column_privilege(r.oid, 'public.auth_log','UPDATE')
    AND NOT has_table_privilege(r.oid, 'public.auth_log','TRUNCATE,TRIGGER')
    AND has_table_privilege(r.oid, 'public.receipt','SELECT')
    AND has_table_privilege(r.oid, 'public.receipt','INSERT')
    AND has_table_privilege(r.oid, 'public.receipt','UPDATE')
    AND NOT has_table_privilege(r.oid, 'public.receipt','DELETE,TRUNCATE,TRIGGER')
FROM pg_roles r
WHERE r.rolname = COALESCE($1::name, current_user)
