ALTER TABLE public.host ADD COLUMN is_public BOOLEAN NOT NULL DEFAULT FALSE;

CREATE INDEX host_public_id_idx ON public.host (id DESC) WHERE is_public;
