-- For a single login, account-migration executes this in its own transaction.
-- It is also safe to run separately before enabling Modpack V2 on an older database.
DO $$
BEGIN
    IF to_regclass('public.modpack_upload_eligibility') IS NULL THEN
        CREATE VIEW public.modpack_upload_eligibility AS
            SELECT id, msid IS NOT NULL AS has_msid FROM public.account;
    END IF;
    -- Check existing installations without replacing their view or changing grants.
    PERFORM id, has_msid FROM public.modpack_upload_eligibility LIMIT 0;
END $$;
