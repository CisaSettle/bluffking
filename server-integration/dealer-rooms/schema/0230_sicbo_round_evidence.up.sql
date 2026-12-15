CREATE TABLE IF NOT EXISTS public.sicbo_round_evidence (
    round_id uuid PRIMARY KEY,
    roster jsonb,
    terminal jsonb,
    settled_proof jsonb,
    CHECK (roster IS NOT NULL OR terminal IS NOT NULL),
    CHECK (settled_proof IS NULL OR (roster IS NOT NULL AND terminal IS NOT NULL))
);
CREATE TABLE IF NOT EXISTS public.sicbo_wager_evidence (
    round_id uuid NOT NULL,
    user_id uuid NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    revision bigint NOT NULL CHECK (revision > 0),
    receipt jsonb NOT NULL,
    PRIMARY KEY (round_id, user_id, revision)
);
CREATE INDEX IF NOT EXISTS sicbo_wager_evidence_user_idx
ON public.sicbo_wager_evidence (user_id);

-- Earlier settled rounds keep their original proof format. Any remaining
-- unsigned open round is retired by Sic Bo's checkpoint recovery.
UPDATE public.game_room_checkpoints
SET state = state || '{"audit":null}'::jsonb
WHERE game = 'sicbo'
  AND jsonb_typeof(state) = 'object'
  AND NOT state ? 'audit';
