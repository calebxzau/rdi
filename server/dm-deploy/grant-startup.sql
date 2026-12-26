-- Run as the database administrator in the DM database after Flyway creates account.
-- rdi_dm must be a dedicated LOGIN role and own any existing DM tables.
BEGIN;
GRANT USAGE, CREATE ON SCHEMA public TO rdi_dm;
GRANT REFERENCES (id) ON public.account TO rdi_dm;
GRANT SELECT (id, name, qq, skin, is_slim) ON public.account TO rdi_dm;

-- The view owner reads the binding. DM only receives a boolean.
CREATE OR REPLACE VIEW public.modpack_upload_eligibility AS
    SELECT id, msid IS NOT NULL AS has_msid FROM public.account;
GRANT SELECT ON public.modpack_upload_eligibility TO rdi_dm;

DO $$
BEGIN
    IF EXISTS (
        SELECT FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'public'
          AND c.relname IN ('host', 'host_member', 'host_mods', 'host_cleanup',
                            'sync_chunk', '_sqlx_migrations', 'modpack', 'modpack_category',
                            'modpack_gallery', 'modpack_maintainer', 'modpack_stats',
                            'modpack_content_snapshot', 'modpack_content_item', 'modpack_blob',
                            'modpack_file_manifest', 'modpack_file_entry', 'modpack_version',
                            'modpack_rev', 'modpack_upload_session', 'modpack_upload_blob')
          AND c.relowner <> 'rdi_dm'::regrole
    ) THEN
        RAISE EXCEPTION 'rdi_dm must own the existing DM tables and _sqlx_migrations';
    END IF;
    IF has_column_privilege('rdi_dm', 'public.account', 'pwd', 'SELECT')
       OR has_column_privilege('rdi_dm', 'public.account', 'msid', 'SELECT')
       OR has_any_column_privilege('rdi_dm', 'public.account', 'INSERT,UPDATE')
       OR has_table_privilege('rdi_dm', 'public.account', 'DELETE,TRUNCATE')
    THEN
        RAISE EXCEPTION 'rdi_dm has excessive account privileges, check role memberships and PUBLIC grants';
    END IF;
END $$;
COMMIT;
