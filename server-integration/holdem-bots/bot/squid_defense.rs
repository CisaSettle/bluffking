//! Squid-token defense for every persona.
//!
//! A squid round pays the winner of each sole main pot a token that is worth
//! far more than the blinds it was won with (up to `2 × penalty_bb` from every
//! unmarked payer per token in blood mode). The persona strategies price only
//! the poker pot, so a player who opened every hand collected every token
//! uncontested and left the bots paying for the whole squid round.
//!
//! When a persona would fold facing a wager, this compares the public squid
//! value of winning the pot instead of letting an opponent win it with the
//! bot's own showdown chance. Inputs are only the bot's own cards, the board,
//! public stacks/commitments, the hand's public actions, public per-seat reads
//! and the public squid state; the estimate never sees another player's cards
//! and never consumes the action RNG.
//!
//! Every opponent in the pot is priced against the range its public line
//! keeps: its preflop width from public VPIP, then the strongest share of it on
//! each street it bet, raised or called, narrower as the wager grows and wider
//! for players who bet often. A range read as any hand the player opens paid
//! off too many value lines: a frequent opener who bet flop, turn and river
//! was still credited with a wide river range, so weak pairs called too often.
//!
//! The room's 7-2 bounty is priced here as the same kind of side value of
//! winning the pot ([`seven_deuce::win_bonus`]).

use super::all_in::{card_bit, keep_strongest, mask, sample_holes_into, HolePools};
use super::commitment::street_index;
use super::opening_read::{self, OpeningReads};
use super::*;
use engine::{Card, Suit};
use rand::{seq::SliceRandom, Rng, RngCore, SeedableRng};
use std::cell::RefCell;

/// Public squid pricing for the actor, supplied by the session.
#[derive(Clone, Debug, Default)]
pub struct SquidDefense {
    /// Current hand's chip step for the opening-bet presets.
    pub small_blind: u32,
    /// Smallest public side-game gain of winning this pot instead of any live
    /// opponent winning it (chips). Zero outside an active squid round.
    pub bonus: f64,
    /// Public reads of the opponents; a missing seat uses the priors.
    pub reads: Vec<SquidRead>,
    /// Public actions of this hand; `None` prices preflop widths alone.
    pub history: Option<Vec<PublicAction>>,
    /// How far a human still in this pot has been collecting more than one
    /// seat's share of the token pots (0 = a fair share within noise or less,
    /// 1 = half a share above it or more): the online read
    /// [`adapt::pot_contest`] of public pot winners, per player, in blood
    /// rounds only. Eases part of [`defend`]'s caution.
    pub contest: f64,
}

/// Smoothed public frequencies of one opponent.
#[derive(Clone, Copy, Debug)]
pub struct SquidRead {
    pub seat: u8,
    /// Share of hands the player enters voluntarily (0..=1).
    pub width: f64,
    /// Share of the player's postflop actions that bet or raise (0..=1).
    pub aggression: f64,
    /// Smoothed share of heads-up opening bets of at most pot the player
    /// folded to, per flop/turn/river, from the player's own public history
    /// (the cross-table profile included): what a squid stab expects.
    pub folds: [f64; 3],
    /// This responder's online result against opening bets on this street.
    pub open_pressure: f64,
    /// How often the player opens the betting in each postflop spot.
    pub opening: OpeningReads,
    /// What the player's called river wagers tabled ([`super::river_bluffs`]).
    pub river_bluffs: Option<[ShoveRead; 3]>,
    pub river_shove_bluffs: Option<[ShoveRead; 4]>,
    /// How the player has answered the bots' own raises on this street and
    /// preflop all-ins ([`adapt::RaiseRead`]); the default is no read.
    pub raise: adapt::RaiseRead,
}

/// Prior preflop width before enough public VPIP evidence exists.
const DEFAULT_WIDTH: f64 = 0.35;
/// Prior postflop bet/raise share, also the neutral aggression reference.
const DEFAULT_AGGRESSION: f64 = 0.40;
/// Prior fold share to an opening postflop bet and its virtual sample size
/// (the same sixteen opportunities at 40% the bet-response reads use).
const FOLD_PRIOR: f64 = 0.40;
const FOLD_PRIOR_WEIGHT: f64 = 16.0;

impl SquidRead {
    pub fn prior(seat: u8) -> Self {
        Self {
            seat,
            width: DEFAULT_WIDTH,
            aggression: DEFAULT_AGGRESSION,
            folds: [FOLD_PRIOR; 3],
            open_pressure: 0.0,
            opening: OpeningReads::default(),
            river_bluffs: None,
            river_shove_bluffs: None,
            raise: adapt::RaiseRead::default(),
        }
    }

    pub(super) fn fold_to_open(
        self,
        street: usize,
        persona: BotPersona,
        field_pressure: f64,
    ) -> f64 {
        let fold = self.folds[street];
        let fold = if fold.is_finite() {
            fold.clamp(0.0, 1.0)
        } else {
            FOLD_PRIOR
        };
        let pressure = if persona == BotPersona::Shark {
            self.open_pressure
        } else {
            field_pressure
        };
        adapt::open_fold(fold, pressure).clamp(0.0, 1.0)
    }

    /// Only a sole responder with chips behind faces the same river price as
    /// the heads-up observations. The live model verifies the profile owner.
    pub(super) fn opening_bet_fold(
        self,
        ctx: &DecisionContext<'_>,
        responder: &SeatPublic,
        field: usize,
        bet: u32,
        opponents: Option<&OpponentModel<'_>>,
    ) -> f64 {
        let street = (ctx.street as usize).saturating_sub(1);
        let ordinary_river = ctx.persona == BotPersona::Shark
            && ctx.street == Street::River
            && ctx.squid_defense.bonus > 0.0
            && ctx.current_bet.0 == 0
            && field == 1
            && !responder.all_in
            && bet < responder.stack
            && bet < ctx.stack_chips
            && bet <= ctx.pot.0;
        if ordinary_river {
            if let Some(read) = opponents
                .and_then(|m| m.river_response_stats(responder.seat))
                .and_then(|stats| {
                    bet_response_bucket(ctx.street, bet, ctx.pot.0)
                        .map(|(street, size)| stats.bet_responses[street][size])
                })
            {
                let fold = (f64::from(read.folded.min(read.faced))
                    + FOLD_PRIOR * FOLD_PRIOR_WEIGHT)
                    / (f64::from(read.faced) + FOLD_PRIOR_WEIGHT);
                return adapt::open_fold(fold, self.open_pressure).clamp(0.0, 1.0);
            }
        }
        self.fold_to_open(street, ctx.persona, ctx.open_pressure)
    }

    /// Ten virtual observations at each prior.
    pub fn observed(seat: u8, stats: &OpponentStats) -> Self {
        let smooth = |hits: u32, total: u32, prior: f64, floor: f64| {
            let total = f64::from(total);
            let hits = f64::from(hits).min(total);
            ((hits + prior * 10.0) / (total + 10.0)).clamp(floor, 1.0)
        };
        Self {
            seat,
            open_pressure: 0.0,
            width: smooth(stats.vpip_hands, stats.hands, DEFAULT_WIDTH, 0.05),
            opening: stats.opening_bets,
            river_bluffs: stats.river_wager_bluffs,
            river_shove_bluffs: stats.river_shove_bluffs,
            raise: adapt::RaiseRead::default(),
            aggression: smooth(
                stats.aggressive_actions,
                stats.postflop_actions,
                DEFAULT_AGGRESSION,
                0.0,
            ),
            folds: std::array::from_fn(|street| {
                // Overbets are a different price; pool the two sizes up to pot.
                let reads = &stats.bet_responses[street][..2];
                let faced: u32 = reads.iter().map(|r| r.faced).sum();
                let folded: u32 = reads.iter().map(|r| r.folded.min(r.faced)).sum();
                (f64::from(folded) + FOLD_PRIOR * FOLD_PRIOR_WEIGHT)
                    / (f64::from(faced) + FOLD_PRIOR_WEIGHT)
            }),
        }
    }
}

/// Fixed simulation seed: independent of the deck, dealer seed and action RNG.
const SEED: u64 = 0x5351_4446_4c49_4e45;
const TRIALS: u32 = 512;
/// Fewer valid joint samples than this leave the persona's fold unchanged.
const MIN_TRIALS: u32 = 256;
/// Showdown-chance factor per opponent still to act on this wager.
pub(super) const WAITING_FACTOR: f64 = 0.85;
/// Share of a call's showdown chance still realised against later betting,
/// preflop/flop/turn/river. Only a river call reaches showdown at this price.
const REALISED: [f64; 4] = [0.75, 0.80, 0.90, 1.0];
/// Estimation margin on everything the call can win.
const MARGIN: f64 = 0.05;
/// Share of the margin a full contest read removes ([`SquidDefense::contest`]).
const MARGIN_EASED: f64 = 0.5;
/// At most this many in-pot opponents are simulated.
pub(super) const MAX_FIELD: usize = 5;
/// Share of the preceding range kept by each full preflop re-raise.
const RERAISE_SHARE: f64 = 0.40;
/// Share of the range kept by a postflop bet of at most half pot, at most
/// pot, and above pot (or all-in), for a player of neutral aggression.
const BET_KEEP: [f64; 3] = [0.60, 0.50, 0.40];
/// Same for a raise over an earlier wager on the street.
const RAISE_KEEP: [f64; 3] = [0.40, 0.32, 0.25];
/// Share of the range kept by a postflop call.
const CALL_KEEP: f64 = 0.70;
/// Bounds of the aggression scaling of a wager's kept share, and of the share.
const AGGRESSION_SCALE: (f64, f64) = (0.70, 1.60);
const KEEP_BOUNDS: (f64, f64) = (0.15, 0.90);
/// Postflop share of each range left as any two cards: the model's own doubt.
/// A negative online read of the aggressor's line ("paid off when called")
/// shrinks it by up to half, like the line's range.
const MODEL_DOUBT: f64 = 0.12;
/// On the turn and river the token counts for at most this many pots. A
/// late-street call against a strong line wins mostly through the model's
/// doubt share, and a token several times the pot otherwise turned that guess
/// into the whole decision.
const LATE_BONUS_POTS: f64 = 2.0;

/// Turn a persona fold into a call when the squid value of winning the pot
/// pays for the call. Any other action is returned unchanged.
pub(super) fn defend(ctx: &DecisionContext<'_>, action: PlayerAction) -> PlayerAction {
    // An all-in already priced with its funded squid outcomes keeps its answer.
    if !matches!(action, PlayerAction::Fold) || ctx.to_call.0 == 0 || ctx.all_in_evidence.is_some()
    {
        return action;
    }
    if call_pays(ctx, ctx.to_call.0.min(ctx.stack_chips)) {
        call_or_all_in(ctx)
    } else {
        action
    }
}

/// The field a call of `call` chips meets, from the `live` opponents.
pub(super) struct CallField<'a> {
    /// What the call plays for: the pot plus the call, less the chips above
    /// what the hero can match (refunded, not won).
    pub pot: f64,
    /// The street's last aggressor, while it is still live.
    pub aggressor: Option<u8>,
    /// Opponents already in the pot: the aggressor first, then the rest in
    /// table order, at most [`MAX_FIELD`].
    pub in_pot: Vec<&'a SeatPublic>,
    /// Opponents the showdown estimate does not simulate: those still to act
    /// on the wager (they may fold) and those beyond the simulated field.
    pub unmodelled: usize,
}

/// [`CallField`] of `call`; `None` while no opponent is in the pot yet.
pub(super) fn call_field<'a>(
    ctx: &DecisionContext<'_>,
    live: &[&'a SeatPublic],
    call: u32,
) -> Option<CallField<'a>> {
    let hero_total = ctx.committed_this_street.0.saturating_add(ctx.stack_chips);
    let refund = live
        .iter()
        .map(|s| s.committed_this_street.saturating_sub(hero_total))
        .max()
        .unwrap_or(0);
    let pot = f64::from(ctx.pot.0.saturating_sub(refund)) + f64::from(call);
    let aggressor = ctx
        .last_aggressor_seat
        .filter(|seat| live.iter().any(|s| s.seat == *seat));
    // Opponents who already matched the wager are in the pot; the rest still
    // act and may fold.
    let (mut in_pot, waiting): (Vec<&SeatPublic>, Vec<&SeatPublic>) =
        live.iter().copied().partition(|s| {
            Some(s.seat) == aggressor || s.all_in || s.committed_this_street >= ctx.current_bet.0
        });
    if in_pot.is_empty() {
        return None;
    }
    in_pot.sort_by_key(|s| Some(s.seat) != aggressor);
    let unmodelled = waiting.len() + in_pot.len().saturating_sub(MAX_FIELD);
    in_pot.truncate(MAX_FIELD);
    Some(CallField {
        pot,
        aggressor,
        in_pot,
        unmodelled,
    })
}

/// What a call of side-value pot is priced at.
pub(super) struct CallQuote {
    /// Expected return of the call: pot share and side value, realised.
    pub value: f64,
    /// What the call plays for: the pot with the call in it plus the side
    /// value.
    pub prize: f64,
    /// The side value of winning the pot, as counted on this street.
    pub side: f64,
    /// Share of the prize the value must clear above the call.
    pub margin: f64,
    /// The same without what this player's earlier results added.
    pub base_margin: f64,
}

impl CallQuote {
    pub(super) fn pays(&self, call: u32, margin: f64) -> bool {
        self.value >= f64::from(call) + margin * self.prize
    }
}

/// Margin added per unit of average loss of the earlier token-priced calls
/// against this player (both as shares of the prize). Above one, so the
/// margin keeps rising while the calls still made lose a fraction of it.
pub(crate) const RESULT_GAIN: f64 = 3.0;

/// Whether putting `call` more chips into this pot against the field facing
/// the hero now is paid for by the showdown share and the side value of
/// winning it ([`seven_deuce::win_bonus`]), with the estimation margin.
pub(super) fn call_pays(ctx: &DecisionContext<'_>, call: u32) -> bool {
    call_quote(ctx, call).is_some_and(|q| q.pays(call, q.margin))
}

/// The pricing of [`call_pays`]; `None` where no side value is in play or
/// the field cannot be priced.
pub(super) fn call_quote(ctx: &DecisionContext<'_>, call: u32) -> Option<CallQuote> {
    let bonus = seven_deuce::win_bonus(ctx);
    if !bonus.is_finite() || bonus <= 0.0 || !ctx.table.is_known() {
        return None;
    }
    if call == 0 {
        return None;
    }
    let live: Vec<&SeatPublic> = ctx
        .table
        .seats
        .iter()
        .filter(|s| s.seat != ctx.seat && !s.folded)
        .collect();
    if live.is_empty() {
        return None;
    }
    let CallField {
        pot,
        aggressor,
        in_pot,
        unmodelled,
    } = call_field(ctx, &live, call)?;
    let (win, share) = showdown(ctx, &in_pot, aggressor, None)?;
    let street = street_index(ctx.street);
    let bonus = if street >= 2 {
        bonus.min(LATE_BONUS_POTS * pot)
    } else {
        bonus
    };
    // No later betting once the call is all-in or every opponent left is.
    let closed = call >= ctx.stack_chips || live.iter().all(|s| s.all_in);
    // A human in this pot who collects more than a fair share of the token
    // pots is getting them from folds like this one, so the caution eases
    // with that read — but only the part the estimate itself covers. The
    // discount for opponents it never simulates (still to act, or beyond the
    // field) stays whole: they are real. What eases is the realisation
    // haircut against the modelled field, and at most half the margin.
    let contest = if ctx.squid_defense.contest.is_finite() {
        ctx.squid_defense.contest.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // A high share of tokens does not imply that calling this player's
    // large bets gains their full showdown value. Where the bots have
    // repeatedly paid this line off, retain the corresponding part of the
    // future-betting discount and margin. The prize itself is unchanged.
    let contest = if ctx.persona == BotPersona::Shark
        && matches!(ctx.street, Street::Flop | Street::Turn)
        && f64::from(call) >= commitment::START_BB * f64::from(ctx.big_blind.max(1))
        && ctx.line_pressure.is_finite()
    {
        contest * (1.0 + ctx.line_pressure.clamp(-1.0, 0.0))
    } else {
        contest
    };
    let realised = if closed {
        1.0
    } else {
        REALISED[street] + (1.0 - REALISED[street]) * contest
    };
    let factor = WAITING_FACTOR.powi(unmodelled as i32) * realised;
    // What these calls lost against this player's wagers so far is owed
    // before the next one: the showdown share above is against a modelled
    // range and credits no later betting, and only results show how far it
    // overstates a call against one player. Calls that break even or win
    // leave the margin alone, so it settles where they stop losing.
    let learned = if ctx.token_call_result.is_finite() {
        (-RESULT_GAIN * ctx.token_call_result).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let base_margin = MARGIN * (1.0 - MARGIN_EASED * contest);
    let margin = base_margin + learned;
    // Chops earn a pot share but no token.
    Some(CallQuote {
        value: factor * (share * pot + win * bonus),
        prize: pot + bonus,
        side: bonus,
        margin,
        base_margin,
    })
}

/// A squid stab bets one of the Shark's own recognisable pot fractions, so an
/// exact size never marks a converted check (a fixed half pot was a tell).
const STAB_SIZES: [f64; 4] = [1.0 / 3.0, 0.50, 2.0 / 3.0, 0.75];
/// Domain separation for the stab-size fork of the bot RNG.
const STAB_FORK: u64 = 0x5351_5354_4142_5349;
/// Share of the answers to a stab that raise it instead of calling; a raised
/// stab is given up and loses the bet.
const STAB_RAISED: f64 = 0.20;
/// Stabs only into at most this many live opponents (all must fold).
const STAB_MAX_FIELD: usize = 2;

/// Turn a postflop check into a bet of a Shark pot fraction when the token makes taking the
/// pot now worth more than checking. Loose players collected most tokens by
/// betting the pots every bot checked to them.
/// Each opponent's fold chance is its own public fold share to an opening bet
/// on this street ([`SquidRead::folds`], its cross-table profile included),
/// moved by the online result of the bots' opening bets into the humans in
/// the pot ([`adapt::open_fold`]), so the stab is priced per player. A called
/// stab is priced against the part of each opponent's range that continues,
/// and a share of the answers raises it off the pot. The bot never leads into
/// the previous street's aggressor while that player still acts behind: the
/// fold share is measured on pots checked to the bettor. A flat 70% of the
/// showdown chance when called, no raises and leads into the bettor made the
/// stab bet too many hands. The check it replaces is priced twice, against
/// the opponents' ranges as their postflop lines narrow them and against the
/// ranges they entered the flop with, and the bet must beat both: the
/// narrowed reading alone put a hand with showdown value far behind (prod
/// 2026-12-06…11, 123 heads-up river spots: modelled share 0.32, 0.46 without
/// the narrowing, 0.44 at showdown) while the fold share stayed the player's
/// average, so pairs were bet as bluffs for hundreds of big blinds in pots
/// where the token was a tenth of the prize. Inputs are the same public data as
/// [`defend`]; the action RNG is never consumed.
pub(super) fn attack(
    ctx: &mut DecisionContext<'_>,
    action: PlayerAction,
    opponents: Option<&OpponentModel<'_>>,
) -> PlayerAction {
    if action != PlayerAction::Check
        || ctx.to_call.0 != 0
        || ctx.street == Street::Preflop
        || !ctx.can_raise
        || ctx.stack_chips == 0
        || ctx.all_in_evidence.is_some()
    {
        return action;
    }
    let bonus = seven_deuce::win_bonus(ctx);
    if !bonus.is_finite() || bonus <= 0.0 || !ctx.table.is_known() {
        return action;
    }
    let live: Vec<&SeatPublic> = ctx
        .table
        .seats
        .iter()
        .filter(|s| s.seat != ctx.seat && !s.folded)
        .collect();
    // Nobody left to fold, or an all-in opponent who cannot.
    if live.is_empty() || live.len() > STAB_MAX_FIELD || live.iter().any(|s| s.all_in) {
        return action;
    }
    // The previous street's last bettor keeps the initiative until it checks.
    let previous = match ctx.street {
        Street::Preflop => return action,
        Street::Flop => Street::Preflop,
        Street::Turn => Street::Flop,
        Street::River => Street::Turn,
    };
    let history: &[PublicAction] = ctx.squid_defense.history.as_deref().unwrap_or_default();
    let initiative = history
        .iter()
        .rev()
        .find(|a| a.street == previous && a.increased_bet)
        .map(|a| a.seat)
        .filter(|seat| *seat != ctx.seat && live.iter().any(|s| s.seat == *seat));
    if initiative.is_some_and(|seat| {
        !history
            .iter()
            .any(|a| a.street == ctx.street && a.seat == seat)
    }) {
        return action;
    }
    let pot = f64::from(ctx.pot.0);
    // Size from a fork of the bot's server-side RNG: the seed never reaches
    // clients, so the size reveals nothing about the hole cards (a hash of
    // public state and the holding could be inverted from the public source),
    // and the action RNG itself is never advanced. Shark sizes snap like its
    // other bets (effective-stack cap included); other personas get their
    // usual size multiplier and jitter.
    let mut fork =
        StdRng::seed_from_u64(ctx.rng.clone().next_u64() ^ STAB_FORK ^ (ctx.street as u64) << 56);
    let size = STAB_SIZES[fork.gen_range(0..STAB_SIZES.len())];
    let bet = if ctx.persona == BotPersona::Shark {
        postflop::river_bet_chips(ctx, size)
    } else {
        let anchor = scaled_bet(ctx.profile, (pot * size).round() as u32);
        let factor =
            fork.gen_range((1.0 - POSTFLOP_BET_SIZE_JITTER)..=(1.0 + POSTFLOP_BET_SIZE_JITTER));
        (f64::from(anchor) * factor).round() as u32
    }
    .max(ctx.big_blind)
    .min(ctx.stack_chips);
    if bet == 0 || pot <= 0.0 {
        return action;
    }
    let folds: Vec<f64> = live
        .iter()
        .map(|s| {
            ctx.squid_defense
                .reads
                .iter()
                .find(|r| r.seat == s.seat)
                .copied()
                .unwrap_or_else(|| SquidRead::prior(s.seat))
                .opening_bet_fold(ctx, s, live.len(), bet, opponents)
        })
        .collect();
    let fold = folds.iter().product::<f64>();
    let Some((win, share)) = showdown(ctx, &live, None, None) else {
        return action;
    };
    // Called: every opponent holds the part of its range that does not fold.
    let continues: Vec<f64> = folds.iter().map(|f| 1.0 - f).collect();
    let Some((called_win, called_share)) = showdown(ctx, &live, None, Some(&continues)) else {
        return action;
    };
    let realised = REALISED[ctx.street as usize];
    let b = f64::from(bet);
    let check = realised * (share * pot + win * bonus);
    let called = realised * (called_share * (pot + 2.0 * b) + called_win * bonus) - b;
    let answered = (1.0 - STAB_RAISED) * called - STAB_RAISED * b;
    let stab = fold * (pot + bonus) + (1.0 - fold) * answered;
    let margin = MARGIN * (pot + bonus);
    if stab <= check + margin {
        return action;
    }
    // The check is worth at least what it wins against the ranges the
    // opponents entered the flop with: the fold share above is the player's
    // measured answer to a bet whatever line it took, so the bet may not also
    // count on that line having left it only hands that beat the bot.
    let Some((wide_win, wide_share)) = showdown_reading(ctx, &live, None, None, false) else {
        return action;
    };
    let wide_check = realised * (wide_share * pot + wide_win * bonus);
    if stab > wide_check + margin {
        emit_bet(ctx, bet)
    } else {
        action
    }
}

/// The [`showdown`] inputs that vary within one review: the opponents' seats,
/// the aggressor and the bits of each `continues` share.
type ShowdownKey = (Vec<u8>, Option<u8>, Option<Vec<u64>>, bool);
type ShowdownMemo = Vec<(ShowdownKey, Option<(f64, f64)>)>;

thread_local! {
    /// [`showdown`] results of the review running on this thread, if any.
    static SHOWDOWN_MEMO: RefCell<Option<ShowdownMemo>> = const { RefCell::new(None) };
}

/// Run `review` with [`showdown`] remembering its results. The layers of one
/// review read the same context and reseed the simulation from [`SEED`], so a
/// repeated call (a call discipline folded, then the squid defence prices
/// again) returns exactly what recomputing it would.
pub(super) fn with_showdown_memo<R>(review: impl FnOnce() -> R) -> R {
    struct Restore(Option<ShowdownMemo>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SHOWDOWN_MEMO.with(|memo| *memo.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(SHOWDOWN_MEMO.with(|memo| memo.borrow_mut().replace(Vec::new())));
    review()
}

/// Hero's outright-win chance and expected pot share against the modelled
/// ranges of `opponents`, by a bounded joint simulation on a fixed seed.
/// `continues` narrows each opponent further to the strongest share of its
/// range that would answer a bet now.
pub(super) fn showdown(
    ctx: &DecisionContext<'_>,
    opponents: &[&SeatPublic],
    aggressor: Option<u8>,
    continues: Option<&[f64]>,
) -> Option<(f64, f64)> {
    showdown_reading(ctx, opponents, aggressor, continues, true)
}

/// [`showdown`] with a choice of how each opponent's postflop line is read:
/// `narrowed` keeps the strongest share of its range at every wager and call
/// (the reading every caller of [`showdown`] gets); otherwise the opponents
/// hold the ranges they entered the flop with.
fn showdown_reading(
    ctx: &DecisionContext<'_>,
    opponents: &[&SeatPublic],
    aggressor: Option<u8>,
    continues: Option<&[f64]>,
    narrowed: bool,
) -> Option<(f64, f64)> {
    let key: ShowdownKey = (
        opponents.iter().map(|s| s.seat).collect(),
        aggressor,
        continues.map(|c| c.iter().map(|share| share.to_bits()).collect()),
        narrowed,
    );
    let cached = SHOWDOWN_MEMO.with(|memo| {
        memo.borrow()
            .as_ref()
            .and_then(|memo| memo.iter().find(|(k, _)| *k == key).map(|(_, r)| *r))
    });
    if let Some(result) = cached {
        return result;
    }
    let result = simulate_showdown(ctx, opponents, aggressor, continues, narrowed);
    SHOWDOWN_MEMO.with(|memo| {
        if let Some(memo) = memo.borrow_mut().as_mut() {
            memo.push((key, result));
        }
    });
    result
}

/// One opponent cannot conflict with a previous draw. In that case every
/// successful trial consumes exactly one unit draw and the same size shuffle.
/// Replay the fixed simulation seed on indices once per street. Neither the
/// weights nor any cards are shared between decisions.
struct HeadsUpTrial {
    draw: f64,
    first: usize,
    second: usize,
}

fn heads_up_trials(remaining: usize) -> &'static [HeadsUpTrial] {
    use std::sync::LazyLock;

    fn plan<const N: usize>() -> Vec<HeadsUpTrial> {
        let mut rng = StdRng::seed_from_u64(SEED);
        (0..TRIALS)
            .map(|_| {
                let draw = rng.gen::<f64>();
                let mut order: [usize; N] = std::array::from_fn(|i| i);
                order.shuffle(&mut rng);
                HeadsUpTrial {
                    draw,
                    first: order[0],
                    second: order[1],
                }
            })
            .collect()
    }
    static FLOP: LazyLock<Vec<HeadsUpTrial>> = LazyLock::new(plan::<45>);
    static TURN: LazyLock<Vec<HeadsUpTrial>> = LazyLock::new(plan::<44>);
    match remaining {
        45 => &FLOP,
        44 => &TURN,
        _ => &[],
    }
}

/// Resolve positions in the deck with the two sampled cards removed.
/// If a draw fails, the seed advances differently. Discard the entire plan
/// and let the ordinary loop below handle the simulation from its start.
fn heads_up_runouts(
    deck: &[Card],
    sampling: &HolePools<'_>,
) -> Option<Vec<(HoleCards, Card, Card)>> {
    let trials = heads_up_trials(deck.len().checked_sub(2)?);
    if trials.is_empty() {
        return None;
    }
    let mut positions = [0usize; 52];
    let index = |c| card_bit(c).trailing_zeros() as usize;
    for (i, &c) in deck.iter().enumerate() {
        positions[index(c)] = i;
    }
    trials
        .iter()
        .map(|trial| {
            let h = sampling.draw_single(trial.draw)?;
            let a = positions[index(h.card1)];
            let b = positions[index(h.card2)];
            let pick = |mut i| {
                i += usize::from(i >= a.min(b));
                i += usize::from(i >= a.max(b));
                deck[i]
            };
            Some((h, pick(trial.first), pick(trial.second)))
        })
        .collect()
}

fn simulate_showdown(
    ctx: &DecisionContext<'_>,
    opponents: &[&SeatPublic],
    aggressor: Option<u8>,
    continues: Option<&[f64]>,
    narrowed: bool,
) -> Option<(f64, f64)> {
    let known = ctx
        .board
        .iter()
        .fold(mask(ctx.hole), |m, c| m | card_bit(c));
    let deck: Vec<Card> = Rank::ALL
        .iter()
        .flat_map(|&r| Suit::ALL.iter().map(move |&s| Card::new(r, s)))
        .filter(|c| known & card_bit(*c) == 0)
        .collect();
    let combos: Vec<HoleCards> = deck
        .iter()
        .enumerate()
        .flat_map(|(i, &a)| deck[i + 1..].iter().map(move |&b| HoleCards::new(a, b)))
        .collect();
    let pools: Vec<Vec<(HoleCards, f64)>> = opponents
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut weights =
                line_weights(ctx, &combos, s.seat, Some(s.seat) == aggressor, narrowed);
            if let Some(keep) = continues.and_then(|c| c.get(i)) {
                keep_strongest(
                    &combos,
                    &mut weights,
                    ctx.board,
                    keep.clamp(KEEP_BOUNDS.0, KEEP_BOUNDS.1),
                );
            }
            combos.iter().copied().zip(weights).collect()
        })
        .collect();
    let mut rng = StdRng::seed_from_u64(SEED);
    let (mut wins, mut shares, mut trials) = (0.0, 0.0, 0u32);
    let sampling = HolePools::new(&pools);
    // Per-trial buffers, refilled in the same order every trial.
    let board_cards = ctx.board.all_cards();
    let mut holes = Vec::with_capacity(pools.len());
    let mut rest: Vec<Card> = Vec::with_capacity(deck.len());
    let mut cards: Vec<Card> = Vec::with_capacity(5);
    let runouts = if pools.len() == 1 && matches!(board_cards.len(), 3 | 4) {
        heads_up_runouts(&deck, &sampling)
    } else {
        None
    };
    for i in 0..TRIALS {
        cards.clear();
        cards.extend_from_slice(&board_cards);
        if let Some(runouts) = &runouts {
            let (h, first, second) = runouts[i as usize];
            holes.clear();
            holes.push(h);
            cards.push(first);
            if cards.len() < 5 {
                cards.push(second);
            }
        } else {
            if !sample_holes_into(&sampling, &mut rng, &mut holes) {
                continue;
            }
            if cards.len() < 5 {
                let used = holes.iter().fold(known, |m, h| m | mask(*h));
                rest.clear();
                rest.extend(deck.iter().copied().filter(|c| used & card_bit(*c) == 0));
                rest.shuffle(&mut rng);
                let missing = 5 - cards.len();
                cards.extend(rest.iter().take(missing));
            }
        }
        let board = BoardCards {
            flop: Some([cards[0], cards[1], cards[2]]),
            turn: Some(cards[3]),
            river: Some(cards[4]),
        };
        let be = engine::eval::board_eval(&board);
        let hero = engine::eval::rank_with_board(&be, &ctx.hole);
        let mut tied = 0u32;
        let mut beaten = false;
        for h in &holes {
            let rank = engine::eval::rank_with_board(&be, h);
            if rank > hero {
                beaten = true;
                break;
            }
            tied += u32::from(rank == hero);
        }
        trials += 1;
        if !beaten {
            if tied == 0 {
                wins += 1.0;
                shares += 1.0;
            } else {
                shares += 1.0 / f64::from(tied + 1);
            }
        }
    }
    (trials >= MIN_TRIALS).then(|| (wins / f64::from(trials), shares / f64::from(trials)))
}

/// Weight of each combo in `seat`'s range given its public line this hand.
fn line_weights(
    ctx: &DecisionContext<'_>,
    combos: &[HoleCards],
    seat: u8,
    is_aggressor: bool,
    narrowed: bool,
) -> Vec<f64> {
    let read = ctx
        .squid_defense
        .reads
        .iter()
        .find(|r| r.seat == seat)
        .copied()
        .unwrap_or_else(|| SquidRead::prior(seat));
    let width = if read.width.is_finite() {
        read.width.clamp(0.05, 1.0)
    } else {
        DEFAULT_WIDTH
    };
    let width = width.max(if is_aggressor {
        mushroom::raise_width(ctx, seat)
    } else {
        0.0
    });
    let aggression = if read.aggression.is_finite() {
        read.aggression.clamp(0.0, 1.0)
    } else {
        DEFAULT_AGGRESSION
    };
    let history: &[PublicAction] = ctx.squid_defense.history.as_deref().unwrap_or_default();
    let own: Vec<(usize, &PublicAction)> = history
        .iter()
        .enumerate()
        .filter(|(_, a)| a.seat == seat && (a.increased_bet || a.is_call_like()))
        .collect();
    // The online layer's read of the human line faced now (0 for bots).
    let last_wager = own
        .iter()
        .rev()
        .find(|(_, a)| a.street == ctx.street && a.increased_bet)
        .map(|(i, _)| *i);
    let pressure = if is_aggressor { ctx.line_pressure } else { 0.0 };
    let token_pot = ctx.squid_defense.bonus > 0.0;

    // Preflop: the public VPIP width, narrower after each re-raise. A player with
    // no voluntary preflop action (a blind who checked) holds any two cards;
    // without a history every seat gets its width.
    let preflop: Vec<_> = own
        .iter()
        .filter(|(_, a)| a.street == Street::Preflop)
        .collect();
    let mut weights = vec![1.0; combos.len()];
    if !preflop.is_empty() || ctx.squid_defense.history.is_none() {
        let reraised = preflop.iter().any(|(i, a)| {
            a.increased_bet
                && history[..*i]
                    .iter()
                    .any(|b| b.street == Street::Preflop && b.increased_bet)
        });
        // Keep the depth of this seat's own raise, not simply the final pot
        // depth. A 3-bettor who calls a 4-bet did not make a 4-bet.
        let raise_depth = preflop_line(history, seat).raised_at;
        let reraises = raise_depth.saturating_sub(1).max(u8::from(reraised));
        let mut pct = width * RERAISE_SHARE.powi(i32::from(reraises));
        if ctx.street == Street::Preflop && last_wager.is_some() {
            pct = adapt::range_width(pct, pressure);
        }
        let order = rfi_priority_order(OpenBucket::Button);
        // One evaluation per hand class (a pure function of the class here).
        let mut by_class = [None; CLASS_SLOTS];
        for (w, h) in weights.iter_mut().zip(combos) {
            let hi = h.card1.rank.max(h.card2.rank);
            let lo = h.card1.rank.min(h.card2.rank);
            let class = (hi, lo, h.card1.suit == h.card2.suit);
            *w = *by_class[class_slot(class)]
                .get_or_insert_with(|| class_mix_in_order(order, class, pct * 100.0));
        }
        if weights.iter().all(|w| *w <= 0.0) {
            weights.fill(1.0);
        }
    }

    // Postflop: each wager or call keeps the strongest share of the range on
    // that street's board; larger wagers keep less, frequent bettors more.
    let scale = (aggression / DEFAULT_AGGRESSION).clamp(AGGRESSION_SCALE.0, AGGRESSION_SCALE.1);
    let blinds = (ctx.squid_defense.small_blind, ctx.big_blind);
    let chances = if own
        .iter()
        .any(|(_, a)| a.street != Street::Preflop && a.increased_bet && a.to_call_before == 0)
    {
        opening_read::chances(history, ctx.table.seats.len(), blinds)
    } else {
        Vec::new()
    };
    for &(index, a) in own
        .iter()
        .filter(|(_, a)| narrowed && a.street != Street::Preflop)
    {
        let mut keep = if a.increased_bet {
            let size = opening_read::public_size(a, blinds);
            let base = if a.to_call_before > 0 {
                RAISE_KEEP[size]
            } else {
                BET_KEEP[size]
            };
            let authored = (base * scale).clamp(KEEP_BOUNDS.0, KEEP_BOUNDS.1);
            // An opening bet keeps at least the share of its spot the player
            // bets at this size, less as this line's online read turns negative.
            chances
                .iter()
                .find(|c| c.index == index && c.seat == seat)
                .map_or(authored, |c| {
                    let prior = if opening_read::large_open(ctx, a) && Some(index) == last_wager {
                        opening_read::field_prior(&read.opening, c, authored)
                    } else {
                        authored
                    };
                    opening_read::keep(&read.opening, c.spot, size, prior, pressure)
                })
                .clamp(KEEP_BOUNDS.0, KEEP_BOUNDS.1)
        } else {
            CALL_KEEP
        };
        if Some(index) == last_wager && ctx.street != Street::Preflop {
            keep = if token_pot && pressure > 0.0 {
                // Bets that keep taking tokens uncontested come with any hand.
                keep + pressure * (KEEP_BOUNDS.1 - keep).max(0.0)
            } else {
                adapt::range_width(keep, pressure)
            }
            .clamp(KEEP_BOUNDS.0, KEEP_BOUNDS.1);
        }
        let mut board = ctx.board.clone();
        if a.street == Street::Flop {
            board.turn = None;
            board.river = None;
        }
        if a.street == Street::Turn {
            board.river = None;
        }
        let residual = if is_aggressor && Some(index) == last_wager {
            all_in::bet_residual(ctx, a)
        } else {
            1.0
        };
        all_in::apply_strength_evidence(combos, &mut weights, &board, keep, false, residual);
    }
    let total: f64 = weights.iter().sum();
    if ctx.street != Street::Preflop && total > 0.0 {
        let doubt = adapt::range_width(MODEL_DOUBT, pressure.min(0.0));
        let uniform = doubt * total / weights.len() as f64;
        for w in &mut weights {
            *w = *w * (1.0 - doubt) + uniform;
        }
    }
    weights
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::shark::tests::opening;
    use engine::card::parse_card;

    #[test]
    fn heads_up_runouts_match_every_draw_and_seeded_shuffle() {
        let mut cards: Vec<_> = Rank::ALL
            .into_iter()
            .flat_map(|rank| Suit::ALL.map(|suit| Card::new(rank, suit)))
            .collect();
        cards.shuffle(&mut StdRng::seed_from_u64(17));
        for n in [47, 46] {
            let deck = &cards[..n];
            let end = n - 1;
            let weighted: Vec<_> = deck
                .iter()
                .enumerate()
                .flat_map(|(i, &a)| {
                    deck[i + 1..].iter().enumerate().map(move |(j, &b)| {
                        (HoleCards::new(a, b), ((i * 7 + j) % 13) as f64 / 13.0)
                    })
                })
                .collect();
            let single = |i: usize, j: usize| vec![(HoleCards::new(deck[i], deck[j]), 1.0)];
            for pool in [weighted, single(end, 0), single(0, 1), single(end - 1, end)] {
                let pools = [pool];
                let sampling = HolePools::new(&pools);
                let planned = heads_up_runouts(deck, &sampling).unwrap();
                assert_eq!(planned.len(), TRIALS as usize);
                let mut rng = StdRng::seed_from_u64(SEED);
                let mut holes = Vec::new();
                for (h, first, second) in planned {
                    assert!(sample_holes_into(&sampling, &mut rng, &mut holes));
                    assert_eq!(holes, [h]);
                    let mut rest: Vec<_> = deck
                        .iter()
                        .copied()
                        .filter(|c| mask(h) & card_bit(*c) == 0)
                        .collect();
                    rest.shuffle(&mut rng);
                    assert_eq!([first, second], rest[..2]);
                }
            }
            let empty = [vec![(HoleCards::new(deck[0], deck[1]), 0.0)]];
            assert!(heads_up_runouts(deck, &HolePools::new(&empty)).is_none());
            let opponents = [single(0, 1), single(2, 3)];
            assert!(heads_up_runouts(deck, &HolePools::new(&opponents)).is_none());
        }
        let one = [vec![(HoleCards::new(cards[2], cards[3]), 1.0)]];
        for n in [45, 50] {
            assert!(heads_up_runouts(&cards[..n], &HolePools::new(&one)).is_none());
        }
    }

    #[test]
    fn full_token_contest_still_respects_a_paid_off_turn_barrel() {
        use crate::bot::preflop_blueprint::snapshot_with;
        use engine::{GameHand, PlayerId, PokerRng};
        use PlayerAction::{Call, Check, Fold, Raise};
        // Nine limpers, seven calls on the flop. Six folds after the pot-sized
        // turn bet. Only the deciding hand and the first four cards are inputs.
        static BOARD: BoardCards = BoardCards {
            flop: Some([
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Five, Suit::Spades),
                Card::new(Rank::Jack, Suit::Diamonds),
            ]),
            turn: Some(Card::new(Rank::Ten, Suit::Diamonds)),
            river: None,
        };
        let mut game = GameHand::new_with_rng(
            (0..9)
                .map(|s| {
                    (
                        PlayerId(u64::from(s) + 1),
                        Chips(if s == 7 { 760_000 } else { 2_000_000 }),
                        s,
                    )
                })
                .collect(),
            4,
            Chips(4_000),
            Chips(2_000),
            PokerRng::from_seed_bytes([7; 32]),
        )
        .with_forced_straddle(Chips(8_000));
        game.start().unwrap();
        for (action, count) in [
            (Call, 8),
            (Check, 5),
            (
                Raise {
                    amount: Chips(48_000),
                },
                1,
            ),
            (Call, 7),
            (Fold, 1),
            (Check, 3),
            (
                Raise {
                    amount: Chips(456_000),
                },
                1,
            ),
            (Fold, 6),
        ] {
            for _ in 0..count {
                game.apply_action(game.current_actor().unwrap(), action.clone())
                    .unwrap();
            }
        }
        let mut stats = OpponentStats {
            hands: 400,
            vpip_hands: 320,
            aggressive_actions: 80,
            postflop_actions: 400,
            ..Default::default()
        };
        stats.opening_bets[1][1][1] = opening_read::OpeningBets {
            chances: 32,
            bets: [2, 4, 10],
        };
        let reads = std::collections::HashMap::from([(0, stats)]);
        let model = OpponentModel::new(&reads);
        let decide = |hole: [&str; 2], pressure| {
            snapshot_with(
                &game,
                |_| {},
                |ctx| {
                    assert_eq!(
                        (ctx.seat, ctx.pot.0, ctx.stack_chips),
                        (7, 912_000, 704_000)
                    );
                    ctx.big_blind = 4_000;
                    ctx.stack_bb = 176;
                    ctx.has_straddle = true;
                    ctx.plain_cash = false;
                    ctx.position = ctx.table.position_of(ctx.seat).unwrap();
                    ctx.board = &BOARD;
                    ctx.hole =
                        HoleCards::new(parse_card(hole[0]).unwrap(), parse_card(hole[1]).unwrap());
                    ctx.last_aggressor_seat = Some(0);
                    ctx.flop_aggressor_seat = Some(0);
                    ctx.line_pressure = pressure;
                    ctx.squid_defense = SquidDefense {
                        history: ctx.public_history.map(<[_]>::to_vec),
                        small_blind: 2_000,
                        contest: 1.0,
                        bonus: 378_281.25,
                        reads: vec![SquidRead::observed(0, &reads[&0])],
                    };
                    let chances =
                        opening_read::chances(ctx.public_history.unwrap(), 9, (2_000, 4_000));
                    assert_eq!(chances.last().unwrap().opponents, 7);
                    table_decision(ctx, Some(&model)).0
                },
            )
        };
        assert_eq!(decide(["Js", "2c"], -0.64), Fold);
        assert_ne!(decide(["Js", "2c"], 0.5), Fold);
        assert_ne!(decide(["8s", "9h"], -0.64), Fold);
    }

    #[test]
    fn both_range_models_reuse_the_recorded_half_pot_frequency() {
        let wager = |amount| PublicAction {
            street: Street::River,
            seat: 1,
            action: PlayerAction::Raise {
                amount: Chips(amount),
            },
            increased_bet: true,
            full_raise: true,
            amount,
            committed_to: amount,
            to_call_before: 0,
            pot_before: 30_456,
        };
        let chances = opening_read::chances(&[wager(15_250)], 2, (50, 100));
        let mut read = SquidRead::prior(1);
        for _ in 0..32 {
            opening_read::observe(&mut read.opening, &chances, 1);
        }
        assert_eq!(read.opening[2][0][0].bets, [32, 0, 0]);

        let [a, b, c, d, e, f, g, h, i] =
            ["As", "Kd", "8c", "5h", "2c", "Qd", "Jh", "Ah", "Ad"].map(|s| parse_card(s).unwrap());
        let board = BoardCards {
            flop: Some([a, b, c]),
            turn: Some(d),
            river: Some(e),
        };
        let combos = [HoleCards::new(f, g), HoleCards::new(h, i)];
        let seats = [0, 1].map(|seat| SeatPublic {
            seat,
            stack: 45_000,
            ..Default::default()
        });
        let weights = |amount, step| {
            let mut rng = StdRng::seed_from_u64(1);
            let history = [wager(amount)];
            let mut ctx = opening(&mut rng, &board, &seats);
            ctx.big_blind = 100;
            ctx.squid_defense.small_blind = step;
            ctx.squid_defense.reads.push(read);
            ctx.public_history = Some(&history);
            ctx.squid_defense.history = Some(history.to_vec());
            (
                LineEvidence::new(&ctx, 1)
                    .with_bet_rates(&ctx, 1)
                    .weight(combos[0]),
                line_weights(&ctx, &combos, 1, true, true)[0],
            )
        };
        let exact = weights(15_228, 50);
        assert_eq!(weights(15_250, 50), exact);
        for other in [weights(15_251, 50), weights(15_250, 10)] {
            assert!(other.0 < exact.0 && other.1 < exact.1);
        }
    }
}
