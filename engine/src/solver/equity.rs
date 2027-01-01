//! Equity estimation by Monte Carlo + exact-enumeration showdown.
//!
//! Public API uses engine types (`HoleCards`, `BoardCards`) — no `rs_poker`
//! leaks (ADR-012). Showdown comparisons reuse the board bitset across opponents.
//!
//! Determinism: all randomness is sourced from a caller-supplied seed
//! (`u64`); the same `(hero, board, opponents, trials, seed)` always produces
//! the same `EquityResult` byte-for-byte (ADR-043 §6).

use crate::card::{Card, Rank, Suit};
use crate::eval::{board_eval, rank_with_board, BoardEval, HandRank};
use crate::hand::{BoardCards, HoleCards};

mod five;
mod mc_rank;

use super::{
    DEFAULT_MC_TRIALS, EARLY_STOP_CHECK_EVERY, EARLY_STOP_HALF_WIDTH, EARLY_STOP_MIN_TRIALS,
    MAX_MC_TRIALS,
};

/// Specifies the opponent(s) for an equity estimate.
#[derive(Debug, Clone)]
pub enum OpponentSpec {
    /// `n` opponents drawing uniformly from the remaining deck.
    Random(u8),
    /// Exact opponent holdings (used for showdown reconstruction).
    Known(Vec<HoleCards>),
    /// Weighted 169-grid range for ONE villain (M1 §1a). Each `RangeBucket`
    /// expands to concrete combos (pair=6, suited=4, offsuit=12); combos that
    /// conflict with hero/board are dropped; one villain is weighted-sampled
    /// per MC trial. If the filtered pool is empty, falls back to `Random(1)`.
    /// Multi-opponent `Range` is OUT of scope for M1.
    Range(Vec<RangeBucket>),
}

/// Weighted range bucket — declared for API forward-compat (v2 only).
#[derive(Debug, Clone)]
pub struct RangeBucket {
    /// 169-grid notation key, e.g. "AKs" / "AKo" / "AA".
    pub hand_key: String,
    /// Weight in `[0.0, 1.0]`.
    pub weight: f32,
}

/// Monte-Carlo early-stop policy (ADR-082). Carried on [`EquityInput`]; set ONLY
/// by [`equity_vs_random`] (the live-coach path). `analyze_spot`, `analyze_replay`,
/// and `poker_tools` build [`EquityInput`] with `early_stop: None`.
#[derive(Debug, Clone, Copy)]
pub struct EarlyStop {
    /// Minimum trials before the CI check is ever evaluated. LOCKED at
    /// [`EARLY_STOP_MIN_TRIALS`]`= 1000` by the coach path.
    pub min_trials: u32,
    /// Stop once the Wilson 95% CI half-width on the combined-equity proportion
    /// is strictly below this (proportion units, NOT pp). LOCKED at
    /// [`EARLY_STOP_HALF_WIDTH`]`= 0.005` (0.5pp) by the coach path.
    pub half_width: f64,
}

/// Input to [`equity`].
#[derive(Debug, Clone)]
pub struct EquityInput {
    pub hero: HoleCards,
    pub board: BoardCards,
    pub opponents: OpponentSpec,
    /// Number of Monte Carlo trials. Clamped to `[1, MAX_MC_TRIALS]` (T5).
    pub trials: u32,
    /// PRNG seed — deterministic same-input ⇒ same-output (ADR-043 §6).
    pub seed: u64,
    /// Optional Monte-Carlo early-stop policy (ADR-082). `None` (the default for
    /// EVERY existing caller) ⇒ the loop runs EXACTLY `trials` iterations,
    /// byte-identical to the pre-ADR-082 behaviour. `Some(..)` ⇒ the COACH path:
    /// after `min_trials`, the loop may stop early once the Wilson 95% CI
    /// half-width on the running combined-equity proportion drops below
    /// `half_width`. The early-stop check reads only accumulated counters — it
    /// NEVER consumes the RNG — so the sample prefix is identical to the full
    /// loop's and the result is still deterministic in
    /// `(hero, board, opponents, trials, seed, early_stop)`. There is NO `Default`
    /// impl hiding this field: every non-coach site shows `early_stop: None` so an
    /// auditor can grep it; [`equity_vs_random`] is the single `Some(..)` site.
    pub early_stop: Option<EarlyStop>,
}

/// Output of [`equity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EquityResult {
    /// Hero's outright-win percentage, 0..=100.
    pub win_pct: u8,
    /// Frequency hero is in a split pot, 0..=100 (the CHOP frequency, NOT the
    /// pot share). A 3-way chop and a 2-way chop both count once here. Do NOT
    /// reconstruct combined equity as `win_pct + tie_pct/2` — that formula
    /// assumes every tie is a 2-way split and overstates equity on multi-way
    /// chops. Use [`EquityResult::equity_pct`] / `combined_pct` instead.
    pub tie_pct: u8,
    /// Hero's combined equity (expected pot share), 0..=100. Each trial/runout
    /// contributes `1.0` on an outright win and `1/N` on an N-way chop, summed
    /// in exact integer units ([`SHARE_SCALE`]) and rounded ONCE at the end —
    /// i.e. a `1/(1+tied_opponents)` weighting. This avoids both the up-to-~1pp
    /// low bias from re-rounding per-runout shares and the multi-way-chop
    /// overstatement from weighting every tie as 0.5. This is the authoritative
    /// equity number.
    pub combined_pct: u8,
}

/// Pot-share scale = LCM(1..=6), so a `1/N` chop with up to 6 players (hero +
/// 5 opponents, the 6-max cap) is an exact integer share (`SHARE_SCALE / N`).
/// Combined equity is accumulated in these units and rounded ONCE at the end.
const SHARE_SCALE: u64 = 60;

impl EquityResult {
    /// Sentinel returned when the input is invalid (duplicate/overlapping
    /// cards); the caller treats it as `ContextNotFound`.
    const INVALID: EquityResult = EquityResult {
        win_pct: 0,
        tie_pct: 0,
        combined_pct: 0,
    };

    /// Build a result from outright-win and chop counts plus the exact
    /// combined-equity score (`share_sum`, in [`SHARE_SCALE`] units: each trial
    /// adds `SHARE_SCALE` on a win and `SHARE_SCALE/N` on an N-way chop),
    /// rounding the combined value ONCE. `share_sum` carries the multi-way pot
    /// share exactly — `wins`/`ties` are kept only for `win_pct`/`tie_pct`.
    fn from_counts(wins: u64, ties: u64, share_sum: u64, trials: u64) -> EquityResult {
        debug_assert!(trials > 0);
        let win_pct = ((wins * 100 + trials / 2) / trials) as u8;
        let tie_pct = ((ties * 100 + trials / 2) / trials) as u8;
        let combined_den = SHARE_SCALE * trials;
        let combined_pct = (((share_sum * 100 + combined_den / 2) / combined_den).min(100)) as u8;
        EquityResult {
            win_pct,
            tie_pct,
            combined_pct,
        }
    }

    /// Combined equity = wins + half of ties — useful for EV / pot-odds
    /// comparisons. Returns the single-rounded `combined_pct` (see field docs).
    pub fn equity_pct(&self) -> u8 {
        self.combined_pct
    }
}

/// Estimate hero equity against `opponents` on `board`.
///
/// Defensive bounds:
/// - `trials` clamped to `[1, MAX_MC_TRIALS]`.
/// - If `board` already contains duplicates or overlaps with `hero`, returns
///   `EquityResult { 0, 0 }` (caller treats as invalid / `ContextNotFound`).
/// - `opponents` clamped to ≤ 5 (max 6-max minus hero).
pub fn equity(input: EquityInput) -> EquityResult {
    estimate::<BoardEval>(input)
}

// Static dispatch keeps both evaluators on exactly the same trial stream.
// The coach simulation and retrospective runout shares use mc_rank::Board.
trait SimulationBoard: Copy {
    const PACKED_FIVE: bool = false;

    fn from_board(board: &BoardCards) -> Self;
    fn rank(self, hole: &HoleCards) -> HandRank;
}

impl SimulationBoard for BoardEval {
    #[inline]
    fn from_board(board: &BoardCards) -> Self {
        board_eval(board)
    }

    #[inline]
    fn rank(self, hole: &HoleCards) -> HandRank {
        rank_with_board(&self, hole)
    }
}

fn estimate<B: SimulationBoard>(input: EquityInput) -> EquityResult {
    // Specialize before the MC loop so preflop draws pay no cache overhead.
    match input.board.count() {
        5 => equity_impl::<B, true, false>(input),
        3 | 4 if matches!(&input.opponents, OpponentSpec::Random(_)) => {
            equity_impl::<B, false, true>(input)
        }
        _ => equity_impl::<B, false, false>(input),
    }
}

const CARD_PAIRS: usize = 52 * 51 / 2;

#[inline]
fn card_index(card: Card) -> usize {
    card.suit as usize * 13 + card.rank as usize
}

/// Dense index for an unordered pair of distinct cards.
#[inline]
fn pair_index(first: Card, second: Card) -> usize {
    let (a, b) = (card_index(first), card_index(second));
    let (lo, hi) = (a.min(b), a.max(b));
    hi * (hi - 1) / 2 + lo
}

fn equity_impl<B: SimulationBoard, const CACHE_RIVER: bool, const CACHE_RUNOUT: bool>(
    input: EquityInput,
) -> EquityResult {
    // Defensive: validate cards are unique.
    let board_cards = input.board.all_cards();
    if board_cards.len() > 5 {
        return EquityResult::INVALID;
    }
    let mut all_known: Vec<Card> = Vec::with_capacity(7);
    all_known.push(input.hero.card1);
    all_known.push(input.hero.card2);
    all_known.extend_from_slice(&board_cards);
    if !crate::card::cards_unique(all_known.iter().copied()) {
        return EquityResult::INVALID;
    }

    let trials = input.trials.clamp(1, MAX_MC_TRIALS);

    // Opponent cap: at most 5 (6-max minus hero). For `Known`, truncate to the
    // SAME cap that drives `n_opp` so the seated opponents, the excluded run-out
    // cards, and the capacity hint all agree. Previously `n_opp` was capped to 5
    // but every Known holding was still seated in the showdown, so a >5-opponent
    // Known spec silently computed equity vs more opponents than the cap implied
    // (audit 2026-06-03).
    const MAX_OPP: usize = 5;

    let opp_holdings: Option<Vec<HoleCards>> = match &input.opponents {
        OpponentSpec::Known(v) if !v.is_empty() => {
            let capped: Vec<HoleCards> = v.iter().take(MAX_OPP).copied().collect();
            // Validate: no overlap with hero/board, no duplicates among opponents.
            let mut combined = all_known.clone();
            for h in &capped {
                combined.push(h.card1);
                combined.push(h.card2);
            }
            if !crate::card::cards_unique(combined.iter().copied()) {
                return EquityResult::INVALID;
            }
            // Audit fix N-2 (2026-05-23): known opponent cards must be
            // excluded from the run-out deck so MC trials never deal a
            // turn/river card that is already in an opponent's hand. The
            // previous build_known path only excluded hero + board cards.
            all_known = combined;
            Some(capped)
        }
        OpponentSpec::Known(_) => None,
        _ => None,
    };

    // M1 §1a: a `Range` models exactly ONE villain. Pre-build the
    // conflict-filtered weighted combo pool here so an empty pool can fall back
    // to `Random(1)` deterministically. `range_pool` is `None` for non-`Range`
    // specs and for a fully-blocked range (→ uniform random villain).
    let range_pool: Option<Vec<(HoleCards, f32)>> = match &input.opponents {
        OpponentSpec::Range(buckets) => {
            let pool = build_range_pool(buckets, &all_known);
            if pool.is_empty() {
                None
            } else {
                Some(pool)
            }
        }
        _ => None,
    };

    let n_opp = match &input.opponents {
        OpponentSpec::Random(n) => (*n).min(MAX_OPP as u8),
        OpponentSpec::Known(v) => (v.len().min(MAX_OPP)) as u8,
        // M1 §1a: `Range` is always exactly one villain.
        OpponentSpec::Range(_) => 1,
    };
    if n_opp == 0 {
        // Heads-up vs ghost: hero always wins by default.
        return EquityResult {
            win_pct: 100,
            tie_pct: 0,
            combined_pct: 100,
        };
    }

    let remaining_deck = deck_minus(&all_known);

    // Known opponents with a postflop board have at most two unknown community
    // cards. ADR-043 §3.1 requires exact enumeration here rather than MC
    // sampling, so retries/cache keys never depend on trial count or seed.
    if let Some(opps) = opp_holdings.as_ref() {
        if board_cards.len() >= 3 {
            // Exact enumeration is not MC (no early-stop hook here, ADR-082 §4).
            return exact_known_runouts(&input.hero, &input.board, opps, &remaining_deck);
        }
    }

    // MC sampling by opponent type:
    //  * Range (M1 weighted villain): sampled villain + a partial draw that
    //    skips the villain's cards (every spot with a villain position).
    //  * Random / Known-preflop (the HOT coach + live-snapshot path): reuse ONE
    //    scratch deck across all trials and draw only the cards we actually need
    //    via a partial Fisher–Yates. Measured baseline showed ~89% of equity()
    //    time was per-trial deck CHURN (a 48-card clone + full 50-swap shuffle
    //    when only ~7 cards are needed) and the showdown Vec-build+sort — NOT
    //    hand evaluation. This path removes both.
    let missing = 5usize.saturating_sub(board_cards.len());
    if let Some(pool) = range_pool.as_ref() {
        let mut wins: u32 = 0;
        let mut ties: u32 = 0;
        // Combined pot share accumulated in SHARE_SCALE units (win → SHARE_SCALE,
        // N-way chop → SHARE_SCALE/N). Kept separate from `ties` so multi-way chops
        // contribute their true 1/N share, not a flat 0.5.
        let mut share_sum: u64 = 0;
        // M1 §1a weighted single villain: sample a villain combo by weight, then
        // deal the missing board cards from the hero/board-free deck, SKIPPING the
        // sampled villain's two cards so a board card can never collide with it.
        //
        // Every spot with a villain position runs this branch (the public spot
        // analyzer and each replay street), so it uses the same estimation-only
        // machinery as the Random path: `EquityRng` and a partial draw from one
        // reused scratch deck, plus a binary search over cumulative weights.
        // The former per-trial ChaCha full-deck shuffle and linear weight walk
        // made a 10k-trial range estimate cost ~8 ms (2026-10-16 p99 audit).
        let mut cumulative: Vec<f64> = Vec::with_capacity(pool.len());
        let mut total_weight = 0.0f64;
        for (_, weight) in pool {
            total_weight += f64::from(*weight);
            cumulative.push(total_weight);
        }
        let mut scratch = remaining_deck;
        let mut rng = EquityRng::new(input.seed);
        let mut runout = [scratch[0]; 5];
        // A river range resamples the same concrete holdings on a fixed board.
        // Reuse only this estimate's exact showdown result per pool entry;
        // sampling, trial counts and integer pot-share accumulation stay intact.
        let mut river = (CACHE_RIVER && missing == 0).then(|| vec![None; pool.len()]);
        for _ in 0..trials {
            let sampled = sample_cumulative(&cumulative, total_weight, &mut rng);
            let v = pool[sampled].0;
            // Partial Fisher–Yates over the scratch deck; drawn villain cards are
            // discarded, which leaves a uniform draw from the deck minus them.
            // The deck holds at least 45 cards, so `missing + 2` draws always fit.
            let mut drawn = 0usize;
            let mut i = 0usize;
            while drawn < missing {
                let j = i + rng.index(scratch.len() - i);
                scratch.swap(i, j);
                let card = scratch[i];
                i += 1;
                if card != v.card1 && card != v.card2 {
                    runout[drawn] = card;
                    drawn += 1;
                }
            }
            let mut sim_board = input.board.clone();
            let mut cursor = 0usize;
            fill_board(&mut sim_board, &mut runout[..missing], &mut cursor);
            let (win, tie, share) = if let Some(outcomes) = river.as_mut() {
                *outcomes[sampled].get_or_insert_with(|| {
                    showdown_share(&input.hero, &sim_board, std::slice::from_ref(&v))
                })
            } else {
                showdown_share(&input.hero, &sim_board, std::slice::from_ref(&v))
            };
            wins += win as u32;
            ties += tie as u32;
            share_sum += share;
        }
        EquityResult::from_counts(wins as u64, ties as u64, share_sum, trials as u64)
    } else if B::PACKED_FIVE
        && n_opp == MAX_OPP as u8
        && matches!(input.opponents, OpponentSpec::Random(_))
        && matches!(missing, 0..=2 | 5)
    {
        // Only the coach uses the packed five-opponent showdown. Keep the
        // canonical evaluator as an independent same-seed reference.
        five::estimate(&input, &remaining_deck, trials, missing)
    } else {
        // `Known` opponents reaching the MC loop are PREFLOP only (postflop
        // Known took the exact-enumeration path above), so their holdings are
        // fixed and we draw only the `missing` board cards. `Random` draws the
        // board plus two cards per opponent. One scratch deck is reused for
        // every trial — `draw_prefix` permutes it in place but keeps it a valid
        // permutation, so the next draw is still uniform without re-init.
        let known_opps = opp_holdings.as_ref();
        let opp_draw_cards = if known_opps.is_some() {
            0
        } else {
            2 * n_opp as usize
        };
        let draw_len = missing + opp_draw_cards;
        let base_board = input.board.clone();
        let mut scratch = remaining_deck;
        // Hot path: estimation-only fast PRNG (see `EquityRng` — NOT a dealing RNG).
        let mut rng = EquityRng::new(input.seed);

        // On the river the board and hero rank never change. Across 10k
        // trials there are only C(45, 2) possible random opponent holdings.
        // Memoize their ranks within THIS estimate, keeping all draws, trial
        // counts and early-stop decisions unchanged. No cross-hand cache or
        // retained private cards.
        let mut river = (CACHE_RIVER && missing == 0).then(|| {
            let be = B::from_board(&base_board);
            let hero_rank = be.rank(&input.hero);
            (be, hero_rank, vec![None; CARD_PAIRS])
        });

        // With hero and the board fixed for one estimate, only C(47, 2)
        // flop runouts or 46 turn runouts can occur. The final board bitset
        // and hero rank are independent of the order of the two drawn cards.
        // Opponent holdings and their ranks still come from each trial.
        let mut runouts =
            CACHE_RUNOUT.then(|| vec![None; if missing == 1 { 52 } else { CARD_PAIRS }]);

        simulate(trials, input.early_stop, || {
            draw_prefix(&mut scratch, draw_len, &mut rng);

            // Inline showdown: pre-convert the board ONCE, rank hero, then
            // compare each opponent with an early-out on the first hand that
            // beats hero. Mirrors `hero_outcome` exactly (loss if any opp
            // outranks hero; win if none tie; tie otherwise) but avoids
            // building+sorting a per-trial Vec and re-converting the board per
            // player.
            let evaluate_runout = || {
                let mut sim_board = base_board.clone();
                fill_board_from_runout(&mut sim_board, &scratch);
                let be = B::from_board(&sim_board);
                (be, be.rank(&input.hero))
            };
            let (be, hero_rank) = if let Some((be, rank, _)) = &river {
                (*be, *rank)
            } else if let Some(cache) = &mut runouts {
                let key = if missing == 1 {
                    card_index(scratch[0])
                } else {
                    pair_index(scratch[0], scratch[1])
                };
                *cache[key].get_or_insert_with(evaluate_runout)
            } else {
                evaluate_runout()
            };
            let mut tied: u32 = 0;
            let mut hero_lost = false;
            if let Some(opps) = known_opps {
                for opp in opps.iter() {
                    let r = be.rank(opp);
                    if r > hero_rank {
                        hero_lost = true;
                        break;
                    } else if r == hero_rank {
                        tied += 1;
                    }
                }
            } else {
                let opp_cards = &scratch[missing..draw_len];
                let mut i = 0;
                while i < opp_cards.len() {
                    let opp = HoleCards::new(opp_cards[i], opp_cards[i + 1]);
                    i += 2;
                    let r = if let Some((_, _, ranks)) = river.as_mut() {
                        *ranks[pair_index(opp.card1, opp.card2)]
                            .get_or_insert_with(|| be.rank(&opp))
                    } else {
                        be.rank(&opp)
                    };
                    if r > hero_rank {
                        hero_lost = true;
                        break;
                    } else if r == hero_rank {
                        tied += 1;
                    }
                }
            }

            (!hero_lost).then_some(tied)
        })
    }
}

/// Both simulation paths consume one complete draw per trial. None is a
/// loss, Some(0) an outright win, and Some(n) a split with n opponents.
#[inline]
fn simulate(
    trials: u32,
    early_stop: Option<EarlyStop>,
    mut showdown: impl FnMut() -> Option<u32>,
) -> EquityResult {
    let mut wins = 0;
    let mut ties = 0;
    let mut share_sum = 0;
    let mut completed: u32 = 0;
    let es_min_trials = early_stop.map(|e| e.min_trials.min(trials));
    for _ in 0..trials {
        match showdown() {
            None => {}
            Some(0) => {
                wins += 1;
                share_sum += SHARE_SCALE;
            }
            Some(tied) => {
                // Up to six players share the pot. SHARE_SCALE is divisible
                // by every possible number of winners.
                ties += 1;
                share_sum += SHARE_SCALE / (1 + u64::from(tied));
            }
        }
        completed += 1;
        // ADR-082 checks the accumulated integer share only at the original
        // cadence. It never consumes randomness or changes the sample prefix.
        if let (Some(min_t), Some(es)) = (es_min_trials, early_stop) {
            if completed >= min_t
                && completed.is_multiple_of(EARLY_STOP_CHECK_EVERY)
                && wilson_half_width(share_sum, completed) < es.half_width
            {
                break;
            }
        }
    }
    EquityResult::from_counts(wins, ties, share_sum, u64::from(completed))
}

/// Wilson-STYLE conservative half-width at 95% (`z = 1.959964`) on the running
/// combined-equity proportion `p̂ = share_sum / (SHARE_SCALE · n)` after `n`
/// completed trials (ADR-082 §2). This is the decision variable the rule table
/// and the displayed `equity_estimate_pct` actually read, so the CI guards the
/// number that matters directly.
///
/// F2 precision nit (2026-06-25): `p̂` is a bounded *fractional-share mean* —
/// each trial contributes 0, 1/SHARE_SCALE, …, or 1 in `SHARE_SCALE = 60` units
/// (split pots), not a true Bernoulli 0/1 outcome — so this is a Wilson-style
/// proxy that plugs the Bernoulli `p(1-p)` variance form into the score
/// interval, NOT an exact Wilson interval for fractional outcomes. `p(1-p)` is
/// the MAXIMUM variance of any `[0,1]`-bounded variable at a given mean, so the
/// proxy OVER-estimates the half-width: it can only ever stop LATER than a tight
/// CI on the true (smaller) variance would, never earlier. It therefore cannot
/// widen the early-stop-vs-full gap (the §5(d) corpus bounds equity drift to
/// ≤1pp with zero verdict flips) and cannot affect fairness/correctness — the
/// conservatism is the safe direction. Pure (no RNG) — the early-stop is a
/// deterministic truncation of an unchanged sample stream.
fn wilson_half_width(share_sum: u64, n: u32) -> f64 {
    debug_assert!(n > 0);
    const Z: f64 = 1.959964;
    let n_f = n as f64;
    let p = (share_sum as f64) / (SHARE_SCALE as f64 * n_f);
    let z2 = Z * Z;
    let denom = 1.0 + z2 / n_f;
    (Z * (p * (1.0 - p) / n_f + z2 / (4.0 * n_f * n_f)).sqrt()) / denom
}

/// Convenience: equity vs N random opponents using the default trial count.
///
/// `seed` from caller (server provides `seed_from_hand_seq`).
///
/// ADR-082: this is the **live-coach** entry point (the ONLY caller is
/// `advisor::analyze_preflop`/`analyze_postflop`, reached via
/// `coach.rs run_solver`). It is the **single** site that opts
/// into the Monte-Carlo early-stop policy — every other `EquityInput` builder
/// (`analyze_spot`, `analyze_replay`, `poker_tools`, all tests) keeps
/// `early_stop: None` so their numbers stay byte-identical to pre-ADR-082.
pub fn equity_vs_random(
    hero: HoleCards,
    board: BoardCards,
    opp_count: u8,
    seed: u64,
) -> EquityResult {
    estimate::<mc_rank::Board>(EquityInput {
        hero,
        board,
        opponents: OpponentSpec::Random(opp_count),
        trials: DEFAULT_MC_TRIALS,
        seed,
        // The ONLY `Some(..)` site (ADR-082 §1).
        early_stop: Some(EarlyStop {
            min_trials: EARLY_STOP_MIN_TRIALS,
            half_width: EARLY_STOP_HALF_WIDTH,
        }),
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Exact share of a completed Hold'em board, including multiway chops up
/// to a full table. As with rank_hand, callers must validate distinct cards.
/// The luck report calls this for each sampled or enumerated runout.
#[inline]
pub fn runout_share(holes: &[HoleCards], hero: usize, board: &BoardCards) -> f64 {
    let board = mc_rank::Board::from_board(board);
    let hero_rank = board.rank(&holes[hero]);
    let mut winners = 1u32;
    for (i, hole) in holes.iter().enumerate() {
        if i == hero {
            continue;
        }
        match board.rank(hole).cmp(&hero_rank) {
            std::cmp::Ordering::Greater => return 0.0,
            std::cmp::Ordering::Equal => winners += 1,
            std::cmp::Ordering::Less => {}
        }
    }
    1.0 / f64::from(winners)
}

/// Hero's outcome in one deterministic showdown, as
/// `(win, tie, share)` where `win`/`tie` are 0/1 flags and `share` is hero's
/// exact pot share in [`SHARE_SCALE`] units: loss → `(0, 0, 0)`; sole win →
/// `(1, 0, SHARE_SCALE)`; N-way chop → `(0, 1, SHARE_SCALE / N)`. Shared by
/// `single_showdown` and `exact_known_runouts` so the share is computed (and
/// accumulated) WITHOUT an intermediate per-runout rounding step.
fn showdown_share(
    hero: &HoleCards,
    board: &BoardCards,
    opponents: &[HoleCards],
) -> (u64, u64, u64) {
    let board = board_eval(board);
    let hero_rank = rank_with_board(&board, hero);
    let mut winners = 1u64;
    for opponent in opponents {
        match rank_with_board(&board, opponent).cmp(&hero_rank) {
            std::cmp::Ordering::Greater => return (0, 0, 0),
            std::cmp::Ordering::Equal => winners += 1,
            std::cmp::Ordering::Less => {}
        }
    }
    if winners == 1 {
        (1, 0, SHARE_SCALE)
    } else {
        // At most six players; each possible tie divides SHARE_SCALE exactly.
        (0, 1, SHARE_SCALE / winners)
    }
}

fn single_showdown(hero: &HoleCards, board: &BoardCards, opponents: &[HoleCards]) -> EquityResult {
    // One deterministic showdown is the `trials == 1` case of `from_counts`:
    // loss → 0/0/0, sole win → 100/0/100, N-way chop → 0/100/(single-rounded
    // `share/SHARE_SCALE`). Delegate so the win/tie/combined rounding lives in
    // exactly one place rather than being re-derived here.
    let (win, tie, share) = showdown_share(hero, board, opponents);
    EquityResult::from_counts(win, tie, share, 1)
}

fn exact_known_runouts(
    hero: &HoleCards,
    board: &BoardCards,
    opponents: &[HoleCards],
    remaining_deck: &[Card],
) -> EquityResult {
    let missing = 5usize.saturating_sub(board.count());
    if missing == 0 {
        return single_showdown(hero, board, opponents);
    }

    let mut total: u64 = 0;
    let mut win_sum: u64 = 0;
    let mut tie_sum: u64 = 0;
    // Accumulate the EXACT per-runout pot share in SHARE_SCALE units (no
    // intermediate per-runout rounding), rounded ONCE over `SHARE_SCALE*total`
    // at the end (mirrors `from_counts`).
    // Re-rounding a per-runout `combined_pct` would re-introduce the up-to-~1pp
    // low bias on chop-heavy boards.
    let mut share_sum: u64 = 0;

    let mut accumulate = |(win, tie, share): (u64, u64, u64)| {
        win_sum += win;
        tie_sum += tie;
        share_sum += share;
        total += 1;
    };

    match missing {
        1 => {
            for &river_or_turn in remaining_deck {
                let mut sim_board = board.clone();
                fill_board_from_runout(&mut sim_board, &[river_or_turn]);
                accumulate(showdown_share(hero, &sim_board, opponents));
            }
        }
        2 => {
            for i in 0..remaining_deck.len() {
                for j in (i + 1)..remaining_deck.len() {
                    let mut sim_board = board.clone();
                    fill_board_from_runout(&mut sim_board, &[remaining_deck[i], remaining_deck[j]]);
                    accumulate(showdown_share(hero, &sim_board, opponents));
                }
            }
        }
        // This helper is only called postflop; fall back to the invalid
        // sentinel rather than doing an accidental preflop C(50,5) enumeration.
        _ => return EquityResult::INVALID,
    }

    if total == 0 {
        return EquityResult::INVALID;
    }

    // Round win/tie/combined ONCE over the full enumeration — identical to
    // `from_counts` (combined accumulated in SHARE_SCALE units), so delegate
    // instead of re-inlining the rounding.
    EquityResult::from_counts(win_sum, tie_sum, share_sum, total)
}

/// Expand a single 169-grid `hand_key` (e.g. "AA" / "AKs" / "AKo") into its
/// concrete `HoleCards` combos: pair → 6, suited → 4, offsuit → 12. Returns an
/// empty `Vec` for an unparseable key (never panics — M1 §1a).
pub(crate) fn expand_range_key(key: &str) -> Vec<HoleCards> {
    let Some((high, low, suited)) = crate::card::parse_hand_class(key) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, &first) in Suit::ALL.iter().enumerate() {
        for (j, &second) in Suit::ALL.iter().enumerate() {
            let include = if high == low {
                i < j
            } else {
                (i == j) == suited
            };
            if include {
                out.push(HoleCards::new(
                    Card::new(high, first),
                    Card::new(low, second),
                ));
            }
        }
    }
    out
}

/// Build the conflict-filtered weighted combo pool for an `OpponentSpec::Range`.
///
/// Each surviving combo carries its bucket weight (clamped to `[0, 1]`); zero-
/// or negative-weight buckets contribute nothing. `used` is hero + board cards;
/// any combo sharing a card with `used` is dropped. The returned pool is what
/// `sample_cumulative` draws one villain from each MC trial.
fn build_range_pool(buckets: &[RangeBucket], used: &[Card]) -> Vec<(HoleCards, f32)> {
    let mut pool: Vec<(HoleCards, f32)> = Vec::new();
    for bucket in buckets {
        // Only positive weights contribute. NaN fails the `> 0.0` test, so a
        // NaN-weight bucket adds nothing (no negated partial-ord comparison).
        if bucket.weight > 0.0 {
            let w = bucket.weight.min(1.0);
            for combo in expand_range_key(&bucket.hand_key) {
                if used.contains(&combo.card1) || used.contains(&combo.card2) {
                    continue;
                }
                pool.push((combo, w));
            }
        }
    }
    pool
}

/// Number of legal villain combos an `OpponentSpec::Range` yields after removing
/// `used` (hero + board) cards — the size of the pool `equity()` samples from.
///
/// Public so callers (e.g. the public poker-math tool endpoints) can validate a
/// range BEFORE running the sim. A result of `0` means the range has no legal
/// combination, in which case `equity()` silently falls back to `Random(1)`;
/// callers that must honour the requested villain model should reject instead.
pub fn range_legal_combos(buckets: &[RangeBucket], used: &[Card]) -> usize {
    build_range_pool(buckets, used).len()
}

/// Weighted-sample the index of one villain hand from the pool's cumulative
/// weights. Determinism comes from the caller's seeded `EquityRng`. The pool is
/// assumed non-empty (the empty case falls back to `Random(1)` before the MC
/// loop).
fn sample_cumulative(cumulative: &[f64], total: f64, rng: &mut EquityRng) -> usize {
    if total <= 0.0 {
        return 0;
    }
    // Uniform target in [0, total) from the top 53 bits, then the first combo
    // whose cumulative weight exceeds it. Zero weights never match (strict >).
    let target = (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 * total;
    cumulative
        .partition_point(|&c| c <= target)
        .min(cumulative.len() - 1)
}

fn deck_minus(used: &[Card]) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::with_capacity(52 - used.len());
    for &r in Rank::ALL.iter() {
        for &s in Suit::ALL.iter() {
            let c = Card::new(r, s);
            if !used.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// Partial Fisher–Yates: draw `k` cards without replacement into `deck[0..k]`.
///
/// Permutes `deck` in place but leaves it a valid permutation of the same
/// multiset, so the SAME scratch buffer can be reused for the next MC trial
/// without re-initialising — the next partial draw is still uniform. This is
/// what makes the MC loop allocation-free (no per-trial deck clone) and turns
/// an O(n) full shuffle into an O(k) draw when only `k ≪ n` cards are needed
/// (k = board fill + 2·opponents ≤ 15; n ≈ 45–50). Same `rng` sequence ⇒ same
/// draws ⇒ deterministic (ADR-043 §6).
#[inline]
fn draw_prefix<T>(deck: &mut [T], k: usize, rng: &mut EquityRng) {
    let n = deck.len();
    let k = k.min(n);
    for i in 0..k {
        // Uniform index in [i, n): `rng.index(n - i)` is in [0, n - i).
        let j = i + rng.index(n - i);
        deck.swap(i, j);
    }
}

/// Fast, deterministic PRNG for equity **estimation** (Monte Carlo sampling).
///
/// This is deliberately NOT a dealing / shuffle RNG. Provably-fair dealing uses
/// [`PokerRng`](crate::rng::PokerRng)/ChaCha20 (ADR-062) and MUST stay there. Equity estimation has
/// no fairness or unpredictability requirement — it only needs good statistical
/// uniformity and determinism from the caller's seed (ADR-043 §6). Once the
/// per-trial allocation churn was removed, ChaCha `fill_bytes` per drawn card
/// became the single largest cost of the loop; SplitMix64 + Lemire index
/// reduction is ~10× cheaper per draw and keeps full same-seed determinism.
struct EquityRng {
    state: u64,
}

impl EquityRng {
    fn new(seed: u64) -> Self {
        // Offset so a zero seed doesn't start the SplitMix sequence at state 0.
        EquityRng {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// SplitMix64 — a well-distributed, fast 64-bit generator.
    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform index in `[0, n)` via Lemire's multiply-shift on the top 32 bits.
    /// Bias ≤ n / 2³² (≈1e-8 for n ≤ 52) — negligible for Monte Carlo estimation.
    #[inline]
    fn index(&mut self, n: usize) -> usize {
        if n <= 1 {
            return 0;
        }
        let r = self.next_u64() >> 32; // top 32 bits
        ((r * n as u64) >> 32) as usize
    }
}

fn fill_board(board: &mut BoardCards, available: &mut [Card], cursor: &mut usize) {
    if board.flop.is_none() {
        let c1 = available[*cursor];
        *cursor += 1;
        let c2 = available[*cursor];
        *cursor += 1;
        let c3 = available[*cursor];
        *cursor += 1;
        board.flop = Some([c1, c2, c3]);
    }
    if board.turn.is_none() {
        board.turn = Some(available[*cursor]);
        *cursor += 1;
    }
    if board.river.is_none() {
        board.river = Some(available[*cursor]);
        *cursor += 1;
    }
}

fn fill_board_from_runout(board: &mut BoardCards, runout: &[Card]) {
    let mut cursor = 0usize;
    if board.flop.is_none() {
        board.flop = Some([runout[0], runout[1], runout[2]]);
        cursor += 3;
    }
    if board.turn.is_none() {
        board.turn = Some(runout[cursor]);
        cursor += 1;
    }
    if board.river.is_none() {
        board.river = Some(runout[cursor]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runout_keys_cover_every_unordered_pair_once() {
        let deck = deck_minus(&[]);
        let mut seen = [false; CARD_PAIRS];
        for (i, &a) in deck.iter().enumerate() {
            for &b in &deck[..i] {
                let key = pair_index(a, b);
                assert_eq!(key, pair_index(b, a));
                assert!(!seen[key]);
                seen[key] = true;
            }
        }
        assert!(seen.into_iter().all(|used| used));
    }

    fn random_spot(turn: Option<Card>, opponents: u8, seed: u64) -> EquityInput {
        EquityInput {
            hero: HoleCards::new(
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Two, Suit::Clubs),
            ),
            board: BoardCards {
                flop: Some([
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Five, Suit::Clubs),
                ]),
                turn,
                river: None,
            },
            opponents: OpponentSpec::Random(opponents),
            trials: DEFAULT_MC_TRIALS,
            seed,
            early_stop: None,
        }
    }

    #[test]
    fn flop_and_turn_cache_match_uncached_draws() {
        let coach = EarlyStop {
            min_trials: EARLY_STOP_MIN_TRIALS,
            half_width: EARLY_STOP_HALF_WIDTH,
        };
        for turn in [None, Some(Card::new(Rank::Five, Suit::Hearts))] {
            for (opponents, seed) in [(1, 0), (3, 0x1234_5678), (5, u64::MAX)] {
                for (trials, early_stop) in [
                    (1, None),
                    (731, Some(coach)),
                    (DEFAULT_MC_TRIALS, None),
                    (DEFAULT_MC_TRIALS, Some(coach)),
                ] {
                    let input = EquityInput {
                        trials,
                        early_stop,
                        ..random_spot(turn, opponents, seed)
                    };
                    let original = equity_impl::<BoardEval, false, false>(input.clone());
                    assert_eq!(equity(input.clone()), original, "{input:?}");
                    assert_eq!(
                        estimate::<mc_rank::Board>(input.clone()),
                        original,
                        "{input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn flop_and_turn_cache_stop_at_the_same_sample_prefix() {
        for turn in [None, Some(Card::new(Rank::Six, Suit::Hearts))] {
            let mut input = random_spot(turn, 5, 42);
            // A deliberately loose bound forces the first eligible check.
            input.early_stop = Some(EarlyStop {
                min_trials: EARLY_STOP_CHECK_EVERY + 1,
                half_width: 0.1,
            });
            let cached = estimate::<mc_rank::Board>(input.clone());
            assert_eq!(
                cached,
                equity_impl::<BoardEval, false, false>(input.clone())
            );
            input.early_stop = None;
            input.trials = EARLY_STOP_CHECK_EVERY * 2;
            assert_eq!(cached, equity_impl::<BoardEval, false, false>(input));
        }
    }

    #[test]
    fn five_opponent_draws_match_every_showdown_on_all_streets() {
        fn check<const MISSING: usize>(input: &EquityInput) {
            let mut used = input.board.all_cards();
            used.extend(input.hero.as_array());
            let mut deck = deck_minus(&used);
            let mut next = five::showdowns::<MISSING>(input, &deck);
            let mut rng = EquityRng::new(input.seed);

            // Compare every trial before rounding, including how many players
            // split the pot. An early loss must not alter the next draw.
            for trial in 0..2048 {
                draw_prefix(&mut deck, MISSING + 10, &mut rng);
                let mut board = input.board.clone();
                fill_board_from_runout(&mut board, &deck);
                let others: [_; 5] = std::array::from_fn(|i| {
                    let j = MISSING + 2 * i;
                    HoleCards::new(deck[j], deck[j + 1])
                });
                let expected = showdown_share(&input.hero, &board, &others);
                let actual = match next() {
                    None => (0, 0, 0),
                    Some(0) => (1, 0, SHARE_SCALE),
                    Some(tied) => (0, 1, SHARE_SCALE / (1 + u64::from(tied))),
                };
                assert_eq!(actual, expected, "{input:?} trial {trial}");
            }
        }

        for seed in [0, 0x1234_5678, u64::MAX] {
            let mut spot = random_spot(None, 5, seed);
            check::<2>(&spot);
            spot.board.turn = Some(Card::new(Rank::Six, Suit::Hearts));
            check::<1>(&spot);
            spot.board.river = Some(Card::new(Rank::Seven, Suit::Diamonds));
            check::<0>(&spot);
            spot.board = BoardCards::empty();
            check::<5>(&spot);
        }
    }

    #[test]
    fn coach_and_canonical_equity_agree_on_all_streets() {
        let flop = random_spot(None, 1, 0).board;
        let turn = BoardCards {
            turn: Some(Card::new(Rank::Six, Suit::Hearts)),
            ..flop.clone()
        };
        let river = BoardCards {
            river: Some(Card::new(Rank::Seven, Suit::Diamonds)),
            ..turn.clone()
        };
        for board in [BoardCards::empty(), flop, turn, river] {
            for (opponents, seed) in [(1, 0), (5, u64::MAX), (8, 0x73af)] {
                let input = EquityInput {
                    board: board.clone(),
                    early_stop: Some(EarlyStop {
                        min_trials: EARLY_STOP_MIN_TRIALS,
                        half_width: EARLY_STOP_HALF_WIDTH,
                    }),
                    ..random_spot(None, opponents, seed)
                };
                let result = equity_vs_random(input.hero, board.clone(), opponents, seed);
                assert_eq!(
                    result,
                    equity_impl::<BoardEval, false, false>(input),
                    "{board:?} {seed}"
                );
            }
        }
    }
}
