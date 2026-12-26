ALTER TABLE public.host
    ADD COLUMN modpack_version_id UUID,
    ADD COLUMN modpack_rev_id INT,
    ADD CONSTRAINT host_modpack_version_fk
        FOREIGN KEY (modpack_id, modpack_version_id)
        REFERENCES public.modpack_version (modpack_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT host_modpack_rev_fk
        FOREIGN KEY (modpack_version_id, modpack_rev_id)
        REFERENCES public.modpack_rev (version_id, id) MATCH FULL ON DELETE RESTRICT;

CREATE INDEX host_modpack_rev_idx
    ON public.host (modpack_version_id, modpack_rev_id)
    WHERE modpack_version_id IS NOT NULL;
