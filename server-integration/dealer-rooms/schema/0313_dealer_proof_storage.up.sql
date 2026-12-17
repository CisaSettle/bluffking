-- Each signed round owns one roster and one terminal. A public draw has no
-- wager receipt, including when recovered by a bettor after a disconnect.
CREATE FUNCTION public.dealer_draw_proof(draw jsonb, roster jsonb, terminal jsonb)
RETURNS jsonb LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT draw || jsonb_build_object('audit',
        jsonb_build_object('roster', roster, 'terminal', terminal) ||
        COALESCE(draw->'audit', '{}'::jsonb))
$$;

-- Missing evidence must fail the page, not return a partial proof.
CREATE FUNCTION public.dealer_payout_proof(body jsonb, draw jsonb, acceptance jsonb)
RETURNS jsonb LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE AS $$
BEGIN
    IF draw IS NULL OR acceptance IS NULL THEN
        RAISE EXCEPTION 'Missing settled wager evidence' USING ERRCODE = 'no_data_found';
    END IF;
    RETURN jsonb_set(body - 'wager_revision', '{fairness}',
        jsonb_set(draw, '{audit,acceptance}', acceptance) || (body->'fairness'));
END $$;

-- Inline the evidence joins into the bounded history or ledger page.
-- Standalone receipts need no evidence. Signed wagers use the exact
-- acceptance revision, never a different bettor or a later amendment.
CREATE FUNCTION public.dealer_receipt(slug text, round_key uuid, bettor uuid, body jsonb)
RETURNS TABLE (details jsonb) LANGUAGE sql STABLE PARALLEL SAFE AS $$
    SELECT CASE WHEN body ? 'wager_revision' THEN public.dealer_payout_proof(
        body, public.dealer_draw_proof(e.settled_proof, e.roster, e.terminal), w.receipt)
        ELSE body END
    FROM (SELECT (body->>'wager_revision')::bigint AS revision) ref
    LEFT JOIN public.dealer_wager_evidence w
        ON w.game = slug AND w.round_id = round_key AND w.user_id = bettor
        AND w.revision = ref.revision
    LEFT JOIN public.dealer_round_evidence e ON e.round_id = w.round_id AND e.game = w.game
$$;

-- Keep every draw-specific field, including historical beacon material.
-- Remove a signature only when its authoritative copy matches exactly.
UPDATE public.dealer_round_evidence
SET settled_proof = CASE WHEN (settled_proof->'audit') - ARRAY['roster','terminal'] = '{}'::jsonb
    THEN settled_proof - 'audit'
    ELSE settled_proof #- '{audit,roster}' #- '{audit,terminal}' END
WHERE settled_proof #> '{audit,roster}' = roster
  AND settled_proof #> '{audit,terminal}' = terminal;

-- Only the mutable history projection is rewritten. Posted wallet rows
-- stay immutable. Verify the full draw and individual acceptance before
-- replacing them with a reference. A solo roll has no such evidence.
UPDATE public.game_records r
SET detail = jsonb_set(r.detail, '{fairness}',
        (r.detail->'fairness') - ARRAY['kind','reveal','dice','total','triple','player_seeds','audit'])
    || jsonb_build_object('wager_revision', w.revision)
FROM public.dealer_wager_evidence w
JOIN public.dealer_round_evidence e USING (game, round_id)
JOIN public.games g ON g.slug = w.game
WHERE w.game = 'sicbo' AND r.game = g.code
  AND r.record_id = w.round_id AND r.user_id = w.user_id
  AND r.detail #> '{fairness,audit,acceptance}' = w.receipt
  AND (r.detail->'fairness') - ARRAY['side','stake','won','delta','jackpot_bonus','jackpot_seed']
      #- '{audit,acceptance}' = public.dealer_draw_proof(e.settled_proof, e.roster, e.terminal);
