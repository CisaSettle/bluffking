CREATE TABLE IF NOT EXISTS public.draw_evidence_signing_key (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    seed bytea NOT NULL CHECK (octet_length(seed) = 32)
);
REVOKE ALL ON TABLE public.draw_evidence_signing_key FROM PUBLIC;
INSERT INTO public.draw_evidence_signing_key (seed)
VALUES (public.gen_random_bytes(32))
ON CONFLICT (singleton) DO NOTHING;
