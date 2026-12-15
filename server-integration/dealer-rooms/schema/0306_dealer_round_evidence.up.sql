-- The signed evidence of dealer-room rounds (game_hub/dealer_evidence.rs):
-- roulette rooms sign the same chain as 押大小, so its two tables serve every
-- dealer game, each row naming its game. Existing rows are 押大小 rounds.
ALTER TABLE public.sicbo_round_evidence RENAME TO dealer_round_evidence;
ALTER TABLE public.dealer_round_evidence
    RENAME CONSTRAINT sicbo_round_evidence_pkey TO dealer_round_evidence_pkey;
ALTER TABLE public.dealer_round_evidence
    RENAME CONSTRAINT sicbo_round_evidence_check TO dealer_round_evidence_check;
ALTER TABLE public.dealer_round_evidence
    RENAME CONSTRAINT sicbo_round_evidence_check1 TO dealer_round_evidence_check1;
ALTER TABLE public.dealer_round_evidence ADD COLUMN game text NOT NULL DEFAULT 'sicbo';
ALTER TABLE public.dealer_round_evidence ALTER COLUMN game DROP DEFAULT;

ALTER TABLE public.sicbo_wager_evidence RENAME TO dealer_wager_evidence;
ALTER TABLE public.dealer_wager_evidence
    RENAME CONSTRAINT sicbo_wager_evidence_pkey TO dealer_wager_evidence_pkey;
ALTER TABLE public.dealer_wager_evidence
    RENAME CONSTRAINT sicbo_wager_evidence_revision_check TO dealer_wager_evidence_revision_check;
ALTER TABLE public.dealer_wager_evidence
    RENAME CONSTRAINT sicbo_wager_evidence_user_id_fkey TO dealer_wager_evidence_user_id_fkey;
ALTER INDEX public.sicbo_wager_evidence_user_idx RENAME TO dealer_wager_evidence_user_idx;
ALTER TABLE public.dealer_wager_evidence ADD COLUMN game text NOT NULL DEFAULT 'sicbo';
ALTER TABLE public.dealer_wager_evidence ALTER COLUMN game DROP DEFAULT;

-- A roulette room's checkpoint gains its round's evidence, empty so far. An
-- open round's wagers have no signed acceptance: the room voids that round
-- when it falls due and releases its reservations.
UPDATE public.game_room_checkpoints
SET state = state || '{"audit":{"receipts":{},"roster":null,"terminal":null}}'::jsonb
WHERE game = 'roulette'
  AND jsonb_typeof(state) = 'object'
  AND NOT state ? 'audit';
