-- Run as the database administrator after dm-master migrate.
-- Use a dedicated, non-owner LOGIN role with no inherited application roles.
BEGIN;
GRANT USAGE ON SCHEMA public TO rdi_dm;
GRANT SELECT (id, name, qq, skin, is_slim) ON public.account TO rdi_dm;
GRANT SELECT (version, success, checksum) ON public._sqlx_migrations TO rdi_dm;
GRANT SELECT, INSERT, UPDATE, DELETE ON
    public.host, public.host_member, public.host_mods, public.host_cleanup, public.sync_chunk
    TO rdi_dm;

DO $$
BEGIN
    IF has_column_privilege('rdi_dm', 'public.account', 'pwd', 'SELECT')
       OR has_any_column_privilege('rdi_dm', 'public.account', 'INSERT,UPDATE')
       OR has_table_privilege('rdi_dm', 'public.account', 'DELETE,TRUNCATE')
       OR has_schema_privilege('rdi_dm', 'public', 'CREATE')
       OR has_table_privilege('rdi_dm', 'public._sqlx_migrations', 'INSERT,UPDATE,DELETE,TRUNCATE')
    THEN
        RAISE EXCEPTION 'rdi_dm has excessive privileges, check role memberships and PUBLIC grants';
    END IF;
END $$;
COMMIT;
