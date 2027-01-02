//! Bounded joint public-range pricing of call versus fold, including side pots.
//! No opponent cards, deck seed, wallet access or settlement mutation.
use super::*;
use engine::{Card, Suit};
use rand::{seq::SliceRandom, SeedableRng};

#[derive(Debug, Clone, Copy)]
pub struct AllInEvidence {
    pub trials: u32,
    pub blueprint_reach: bool,
    pub exact_river: bool,
    pub call_minus_fold: f64,
    /// The squid component of call_minus_fold, when the side game was priced.
    pub squid_call_minus_fold: Option<f64>,
    /// Width used to weight the preflop aggressor's shove range.
    pub preflop_shove_width: Option<f64>,
    pub margin: f64,
}

#[derive(Debug, Clone)]
pub struct AllInPublic {
    /// Total hand contributions, including dead money and earlier streets.
    pub contributions: Vec<(u8, u32)>,
    /// Posted big-blind ante is shared dead money, not a personal pot cap.
    pub shared_ante: Option<(u8, u32)>,
    pub squid: Option<SquidPublic>,
    pub mushrooms: Option<MushroomPublic>,
}

impl AllInPublic {
    /// A call closes the betting even though the bettor still has chips.
    /// Both the session and the range model must recognise this spot. On the
    /// river the wager is an all-in for everything its caller can lose and is
    /// priced as one.
    pub(crate) fn covered_call(
        street: Street,
        seat: u8,
        to_call: Chips,
        seats: &[SeatPublic],
    ) -> bool {
        if street == Street::Preflop {
            return false;
        }
        let Some(hero) = seats.iter().find(|s| s.seat == seat && !s.folded) else {
            return false;
        };
        let mut others = seats.iter().filter(|s| s.seat != seat && !s.folded);
        hero.stack > 0
            && to_call.0 >= hero.stack
            && others.next().is_some_and(|s| {
                !s.all_in
                    && s.stack > 0
                    && s.committed_this_street
                        .checked_sub(hero.committed_this_street)
                        == Some(to_call.0)
            })
            && others.next().is_none()
    }
}

/// Planted chips the small blind takes by winning the main pot alone.
#[derive(Debug, Clone)]
pub struct MushroomPublic {
    pub small_blind: u8,
    pub planted: Vec<(u8, u32)>,
}

impl MushroomPublic {
    /// The hero's result when `winner` is the main pot's sole winner.
    pub(super) fn value(&self, hero: u8, winner: Option<u8>) -> f64 {
        if winner != Some(self.small_blind) {
            return 0.0;
        }
        let chips = |own: bool| -> f64 {
            self.planted
                .iter()
                .filter(|(seat, _)| (*seat == hero) == own)
                .map(|(_, chips)| f64::from(*chips))
                .sum()
        };
        if hero == self.small_blind {
            chips(false)
        } else {
            -chips(true)
        }
    }
}

#[derive(Debug, Clone)]
pub struct SquidPublic {
    pub blood: bool,
    pub unit: u64,
    pub seats: Vec<u8>,
    pub marks: Vec<u32>,
    pub weights: Vec<u32>,
    pub remaining: u32,
    pub next_award: u32,
    /// Includes eligible participants sitting out this poker hand.
    pub stacks: Vec<u32>,
    /// Departed holders collect at settlement but never win another token.
    pub banked: Vec<(u32, u32)>,
}

/// Street, depth, straddle, previous own action, and prior aggression remain
/// distinct. Short stacks have their own bucket instead of missing learning.
pub fn all_in_context(
    street: Street,
    total: u32,
    bb: u32,
    straddle: bool,
    seat: u8,
    actions: impl IntoIterator<Item = (u8, PlayerAction)>,
) -> Option<usize> {
    if bb == 0 {
        return None;
    }
    let depth = if total <= bb.saturating_mul(20) {
        0
    } else if total <= bb.saturating_mul(100) {
        1
    } else if total <= bb.saturating_mul(200) {
        2
    } else {
        3
    };
    let mut returning = false;
    let mut raises = 0usize;
    for (s, a) in actions {
        returning |= s == seat;
        raises += usize::from(matches!(
            a,
            PlayerAction::Raise { .. } | PlayerAction::AllIn
        ));
    }
    let street = match street {
        Street::Preflop => 0,
        Street::Flop => 1,
        Street::Turn => 2,
        Street::River => 3,
    };
    Some(
        street * 64
            + raises.min(3) * 16
            + usize::from(straddle) * 8
            + usize::from(returning) * 4
            + depth,
    )
}

pub(super) fn card_bit(c: Card) -> u64 {
    1u64 << (c.rank as u8 * 4 + c.suit as u8)
}
pub(super) fn mask(h: HoleCards) -> u64 {
    card_bit(h.card1) | card_bit(h.card2)
}

/// For a deep preflop re-shove, start at the chart's raise depth.
/// A raise beyond the pot after calling uses the next tighter chart.
/// Cap the wager at the stack the responder can contest.
fn deep_reshove_prior(ctx: &DecisionContext<'_>, index: usize) -> Option<f64> {
    let history = ctx.public_history?;
    let a = &history[index];
    if ctx.street != Street::Preflop || !a.full_raise || ctx.big_blind == 0 {
        return None;
    }
    let effective = a
        .committed_to
        .min(ctx.committed_this_street.0.saturating_add(ctx.stack_chips));
    let prior = history[..index].iter().filter(|x| x.full_raise).count();
    if prior == 0 || effective <= ctx.big_blind.saturating_mul(200) {
        return None;
    }
    let before = a.committed_to.saturating_sub(a.amount);
    let raise = effective
        .saturating_sub(before)
        .saturating_sub(a.to_call_before);
    let over = raise > a.pot_before.saturating_add(a.to_call_before);
    Some(preflop::raiser_width(ctx, prior + 1 + usize::from(over)))
}

fn range_width(
    ctx: &DecisionContext<'_>,
    model: &OpponentModel<'_>,
    seat: &SeatPublic,
    index: usize,
    prior: Option<f64>,
) -> f64 {
    let history = ctx.public_history.unwrap_or_default();
    let a = &history[index];
    let mut width = prior.unwrap_or(if ctx.street == Street::Preflop {
        0.12
    } else {
        0.25
    });
    // An earlier-street shove stays an earlier-street read.
    let actions = history[..index]
        .iter()
        .filter(|x| x.street == a.street)
        .map(|x| {
            (
                x.seat,
                if x.full_raise {
                    x.action.clone()
                } else if x.is_call_like() || x.increased_bet {
                    PlayerAction::Call
                } else {
                    x.action.clone()
                },
            )
        });
    if let Some(bucket) = all_in_context(
        a.street,
        a.committed_to,
        ctx.big_blind,
        ctx.has_straddle,
        seat.seat,
        actions,
    ) {
        if let Some(stats) = model.by_seat.get(&seat.seat) {
            // Four observations can start cautious adaptation; the Wilson
            // lower bound still shrinks sparse frequencies substantially.
            let read = stats.all_in_reads[bucket / 32][bucket % 32];
            if let Some(frequency) = read.lower_frequency(4) {
                width = width.max(frequency);
            }
        }
    }
    if ctx.last_aggressor_seat == Some(seat.seat) {
        width = adapt::range_width(width, ctx.line_pressure);
    }
    width.max(mushroom::raise_width(ctx, seat.seat))
}

/// Share of an opponent's modelled range left as any two cards, whatever its
/// line: the model's own uncertainty, not a read.
const MODEL_DOUBT: f64 = 0.10;

/// Range floor for an opponent whose last action was an all-in on the current
/// street, as shares of the whole range by made-hand strength on the current
/// board: below the median combo (`air`), and between the median and the 85th
/// percentile (`mid`). `draws` is the part of each of those two bands that
/// holds a strong draw (eight or more outs); a band without such combos gives
/// its whole share to the rest.
#[derive(Clone, Copy)]
struct ShoveFloor {
    air: f64,
    mid: f64,
    draws: [f64; 2],
    /// Larger wagers lean on the betting line instead of the pooled floor.
    size_discount: bool,
}

/// Measured on 301 prod human river shoves against bots (2026-11-08..12): 27%
/// below the median, 37% in between, 36% above. Without it the compounded
/// street-by-street narrowing read a river shove as near-nuts, and bots folded
/// 72% against below-median shoves where 60% breaks even, paying every river
/// bluff.
///
/// With one opponent left the split does not depend on the size: on 1,408
/// prod river shoves (2026-12-18..2027-01-01) the two lower bands held 68% up
/// to half the pot, 68% up to the pot, 69% up to twice the pot and 69%
/// beyond, and the same in both halves of the sample. A discount for size had
/// the largest shoves at 2% weak, and the Shark folded to 93% of them.
const RIVER_SHOVE: ShoveFloor = ShoveFloor {
    air: 0.27,
    mid: 0.37,
    draws: [0.0; 2],
    size_discount: false,
};

/// With more players still in, the same calls on real cards did not beat
/// their price (43 replayed decisions, equity 30% at a price of 32%), so a
/// large shove keeps the narrower range.
const RIVER_SHOVE_MULTIWAY: ShoveFloor = ShoveFloor {
    size_discount: true,
    ..RIVER_SHOVE
};

/// Measured on 579 prod human turn shoves that left a bot heads-up
/// (2026-12-01..09): 35% below the median (28% of them strong draws), 37% in
/// between (23% draws), 28% above, with no trend across shove sizes from a
/// third of the pot to five pots, and the same split in both halves of the
/// sample. The flop narrowing plus a top-quarter shove read had the Shark
/// fold 75% of the time to turn shoves of 0.75 pot or more, giving up hands
/// with 49% equity against the shover's actual cards where 36% broke even.
const TURN_SHOVE: ShoveFloor = ShoveFloor {
    air: 0.35,
    mid: 0.37,
    draws: [0.28, 0.23],
    size_discount: false,
};

/// The turn shoves that went over a wager instead of opening the betting
/// (197 of 694, prod 2026-12-01..11): 27% below the median (34% of them
/// strong draws), 29% in between (26% draws), 44% above, against 36/36/29%
/// for the ones that opened it, which [`TURN_SHOVE`] matches.
const TURN_RESHOVE: ShoveFloor = ShoveFloor {
    air: 0.27,
    mid: 0.29,
    draws: [0.34, 0.26],
    size_discount: false,
};

/// Measured on 596 prod human flop shoves made with one opponent left
/// (2026-12-01..11), the same split in both halves of the sample. Opening
/// the betting (396): 38% below the median (14% of them strong draws), 35%
/// in between (3% draws), 27% above. Over a wager (200): 35% (28% draws),
/// 32% (16% draws), 33% above. Without a floor the top-quarter shove read
/// had the Shark fold 56% of the time to a heads-up flop shove; the folds
/// the floors turn into calls held 50% equity against the shover's actual
/// cards where 36% broke even.
const FLOP_SHOVE: ShoveFloor = ShoveFloor {
    air: 0.38,
    mid: 0.35,
    draws: [0.14, 0.03],
    size_discount: false,
};
const FLOP_RESHOVE: ShoveFloor = ShoveFloor {
    air: 0.35,
    mid: 0.32,
    draws: [0.28, 0.16],
    size_discount: false,
};

/// Population shove bands are priors, not a permanent bluff quota for
/// every player. A value-heavy line can reduce the weak/middle mass to the
/// model's uncertainty floor; repeated uncontested wins can raise it to 85%.
/// These are bounded strategy adjustments, not calibrated card frequencies.
fn shove_bands(floor: &ShoveFloor, pressure: f64, pot_fraction: f64) -> (f64, f64) {
    let pressure = if pressure.is_finite() {
        pressure.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Where the sample does not show the split at every size, the betting line
    // carries more weight than an unconditional floor as the wager grows.
    let size_discount = if floor.size_discount {
        (2.0 * pot_fraction).max(1.0).powf(-1.5)
    } else {
        1.0
    };
    let prior = (floor.air + floor.mid) * size_discount;
    let weak = if pressure < 0.0 {
        prior + pressure * (prior - MODEL_DOUBT.min(prior * 0.5))
    } else {
        prior + pressure * 0.5 * (0.85 - prior)
    };
    let scale = weak / (floor.air + floor.mid);
    (floor.air * scale, floor.mid * scale)
}

/// Reconstruct the folder's likelihood through its last action before applying
/// today's known blockers. An unseen turn, river or Shark pocket may remove
/// combos from today's posterior, but cannot set yesterday's fold cutoff.
fn postflop_folder(
    ctx: &DecisionContext<'_>,
    seat: u8,
    reach: &preflop_blueprint::FlopReach,
    available: &[Card],
) -> Vec<(HoleCards, f64)> {
    let Some(flop) = ctx.board.flop else {
        return Vec::new();
    };
    let deck = terminal::unseen_cards(flop.into_iter().fold(0, |m, c| m | card_bit(c)));
    let mut range: Vec<_> = deck
        .iter()
        .enumerate()
        .flat_map(|(i, &a)| deck[i + 1..].iter().map(move |&b| HoleCards::new(a, b)))
        .filter_map(|h| reach.weight(seat, h).filter(|w| *w > 0.).map(|w| (h, w)))
        .collect();
    for a in ctx
        .public_history
        .unwrap_or_default()
        .iter()
        .filter(|a| a.seat == seat && a.street != Street::Preflop)
    {
        let folded = a.action == PlayerAction::Fold;
        let fraction = if folded {
            (1. - f64::from(a.to_call_before) / f64::from(a.pot_before.max(1))).clamp(0.25, 0.92)
        } else if a.increased_bet {
            0.28
        } else if a.is_call_like() {
            0.55
        } else {
            continue;
        };
        let street_board = BoardCards {
            flop: Some(flop),
            turn: (a.street != Street::Flop)
                .then_some(ctx.board.turn)
                .flatten(),
            river: (a.street == Street::River)
                .then_some(ctx.board.river)
                .flatten(),
        };
        let public = street_board.iter().fold(0, |m, c| m | card_bit(c));
        let (holes, mut weights): (Vec<_>, Vec<_>) = range
            .into_iter()
            .filter(|(h, _)| mask(*h) & public == 0)
            .unzip();
        apply_strength_evidence(&holes, &mut weights, &street_board, fraction, folded, 1.0);
        range = holes.into_iter().zip(weights).collect();
        if folded {
            let initial: f64 = range
                .iter()
                .filter_map(|(h, _)| reach.weight(seat, *h))
                .sum();
            if initial <= 0. {
                return Vec::new();
            }
            let doubt = MODEL_DOUBT * range.iter().map(|(_, w)| w).sum::<f64>() / initial;
            let allowed = available.iter().fold(0, |m, &c| m | card_bit(c));
            return range
                .into_iter()
                .filter(|(h, _)| mask(*h) & !allowed == 0)
                .filter_map(|(h, w)| {
                    Some((h, w * (1. - MODEL_DOUBT) + doubt * reach.weight(seat, h)?))
                })
                .collect();
        }
    }
    Vec::new()
}

/// Prior actions keep their selection effect. A river shove's narrowed range
/// fills the share left after the population bands, adjusted by the current
/// aggressor's public line read. Earlier all-ins keep their own prior.
fn pools(
    ctx: &DecisionContext<'_>,
    model: &OpponentModel<'_>,
    live: &[SeatPublic],
    deck: &[Card],
    reach: Option<&preflop_blueprint::FlopReach>,
) -> (Vec<Vec<(HoleCards, f64)>>, Option<f64>) {
    let order = rfi_priority_order(OpenBucket::Button);
    let combos: Vec<_> = deck
        .iter()
        .enumerate()
        .flat_map(|(i, &a)| deck[i + 1..].iter().map(move |&b| HoleCards::new(a, b)))
        .collect();
    let history = ctx.public_history.unwrap_or_default();
    let mut preflop_shove_width = None;
    // A river wager that covers the caller is an all-in for everything
    // the caller can lose, whatever its bettor keeps behind.
    let covering = ctx.street == Street::River
        && AllInPublic::covered_call(ctx.street, ctx.seat, ctx.to_call, ctx.table.seats);
    let covers =
        |seat: &SeatPublic| covering && !seat.folded && Some(seat.seat) == ctx.last_aggressor_seat;
    let pools = live
        .iter()
        .map(|seat| {
            if let Some(native) = reach.filter(|r| {
                seat.folded && r.players.iter().any(|p| p.seat == seat.seat && !p.folded)
            }) {
                return postflop_folder(ctx, seat.seat, native, deck);
            }
            let mut weights: Vec<f64> = combos
                .iter()
                .map(|&h| reach.and_then(|r| r.weight(seat.seat, h)).unwrap_or(1.0))
                .collect();
            // Every dealt hand removes cards. A preflop folder has no later
            // selection, and its private cards never contend for a pot.
            if seat.folded
                && reach.is_some_and(|r| r.players.iter().any(|p| p.seat == seat.seat && p.folded))
            {
                return combos
                    .iter()
                    .copied()
                    .zip(weights)
                    .filter(|(_, w)| *w > 0.0)
                    .collect();
            }
            // Uncertainty about the postflop action can restore the initial
            // range. It cannot introduce a private hand with zero prior mass.
            let mut prior = reach.map(|_| weights.clone());
            let last = history.iter().rposition(|a| a.seat == seat.seat);
            let facing_wager = history.iter().rposition(|a| {
                a.street == ctx.street && Some(a.seat) == ctx.last_aggressor_seat && a.increased_bet
            });
            // Match shove_read::tabled: count opponents at the wager. A fold
            // behind a multiway shove cannot turn it into a heads-up sample.
            let shoved_now = (seat.all_in || covers(seat))
                && last
                    .is_some_and(|i| history[i].increased_bet && history[i].street == ctx.street);
            let heads_up = ctx.table.live_opponents(ctx.seat) == Some(1)
                && last.is_some_and(|i| {
                    !history[i + 1..]
                        .iter()
                        .any(|a| a.action == PlayerAction::Fold)
                });
            let over_wager = last.is_some_and(|i| history[i].to_call_before > 0);
            let shove_floor = match ctx.street {
                _ if !shoved_now => None,
                Street::River if ctx.table.live_opponents(ctx.seat) == Some(1) => Some(RIVER_SHOVE),
                Street::River => Some(RIVER_SHOVE_MULTIWAY),
                Street::Turn if heads_up && over_wager => Some(TURN_RESHOVE),
                Street::Turn if heads_up => Some(TURN_SHOVE),
                Street::Flop if heads_up && over_wager => Some(FLOP_RESHOVE),
                Street::Flop if heads_up => Some(FLOP_SHOVE),
                _ => None,
            };
            // The population bands are a prior: what this player tabled after
            // called shoves in the same situation moves them, either way
            // ([`shove_read`]).
            let stats = model.by_seat.get(&seat.seat);
            let shove_floor = shove_floor.map(|floor| {
                let read = shove_read::bands(
                    stats,
                    ctx.street,
                    over_wager,
                    shove_read::Bands {
                        air: floor.air,
                        mid: floor.mid,
                        draws: floor.draws,
                    },
                );
                ShoveFloor {
                    air: read.air,
                    mid: read.mid,
                    draws: read.draws,
                    ..floor
                }
            });
            let shove_floor = shove_floor.as_ref();
            for (index, a) in history
                .iter()
                .enumerate()
                .filter(|(_, a)| a.seat == seat.seat && (a.increased_bet || a.is_call_like()))
            {
                if a.street == Street::Preflop && reach.is_some() {
                    continue;
                }
                let terminal_shove =
                    (seat.all_in || covers(seat)) && a.increased_bet && Some(index) == last;
                // Keep the flop bettor's range within each turn band. Restoring
                // the initial prior here gives discarded hands full bluff weight.
                if terminal_shove
                    && shove_floor.is_some()
                    && a.street == Street::Turn
                    && history[..index]
                        .iter()
                        .any(|x| x.seat == seat.seat && x.street == Street::Flop && x.increased_bet)
                {
                    prior = Some(weights.clone());
                }
                let deep = terminal_shove
                    .then(|| deep_reshove_prior(ctx, index))
                    .flatten();
                let fraction = if terminal_shove {
                    range_width(ctx, model, seat, index, deep)
                } else if a.increased_bet {
                    // A short all-in elsewhere in the pot also sends ordinary
                    // side-pot bets through this estimator. Their current
                    // aggressor's online read must not disappear just because
                    // this bettor still has chips. Apply it once to the wager
                    // faced, not to earlier streets or another player's line.
                    if Some(index) == facing_wager {
                        adapt::range_width(0.28, ctx.line_pressure)
                    } else {
                        0.28
                    }
                } else {
                    0.55
                };
                if a.street == Street::Preflop {
                    if ctx.street == Street::Preflop
                        && terminal_shove
                        && Some(index) == facing_wager
                    {
                        preflop_shove_width = Some(fraction);
                    }
                    for (w, h) in weights.iter_mut().zip(&combos) {
                        let hi = h.card1.rank.max(h.card2.rank);
                        let lo = h.card1.rank.min(h.card2.rank);
                        let inside = class_mix_in_order(
                            order,
                            (hi, lo, h.card1.suit == h.card2.suit),
                            fraction * 100.0,
                        );
                        // Give uncertainty a share of the deep shove range.
                        // A flat 0.04 on every combo would outweigh an
                        // entire 3.5% value range.
                        let noise = if deep.is_some() {
                            0.04 * fraction
                        } else {
                            0.04
                        };
                        *w *= noise + 0.96 * inside;
                    }
                } else {
                    let mut board = ctx.board.clone();
                    if a.street == Street::Flop {
                        board.turn = None;
                        board.river = None;
                    }
                    if a.street == Street::Turn {
                        board.river = None;
                    }
                    let residual = if Some(index) == facing_wager && !terminal_shove {
                        bet_residual(ctx, a)
                    } else {
                        1.0
                    };
                    apply_strength_evidence(
                        &combos,
                        &mut weights,
                        &board,
                        fraction,
                        false,
                        residual,
                    );
                }
            }
            // Each narrowing step is an authored guess, and several of them
            // compound into near-certainty of a strong hand, which folded two
            // pair to a 2-chip river shove into a 4,000 pot (sim 2026-11-11).
            // Postflop, keep a fixed share of any-two holdings so a cheap price is
            // always judged against some bluffs; it cannot justify a call at
            // a real price by itself.
            let total: f64 = weights.iter().sum();
            let prior_at = |i: usize| prior.as_ref().map_or(1.0, |w| w[i]);
            if let Some(floor) = shove_floor.filter(|_| total > 0.0) {
                let be = engine::eval::board_eval(ctx.board);
                let ranks: Vec<_> = combos
                    .iter()
                    .map(|h| engine::eval::rank_with_board(&be, h))
                    .collect();
                let mut sorted = ranks.clone();
                sorted.sort_unstable();
                // Share of combos strictly weaker, so equal ranks share a band.
                let band = |r: &HandRank| {
                    let below = sorted.partition_point(|x| x < r) as f64 / sorted.len() as f64;
                    usize::from(below >= 0.5) + usize::from(below >= 0.85)
                };
                let bands: Vec<_> = ranks.iter().map(band).collect();
                let drawing: Vec<bool> = combos
                    .iter()
                    .zip(&bands)
                    .map(|(h, &b)| {
                        b < 2 && floor.draws[b] > 0.0 && draw_strength(*h, ctx.board) >= 8
                    })
                    .collect();
                let count = |b, draw| {
                    bands
                        .iter()
                        .zip(&drawing)
                        .enumerate()
                        .filter(|(_, (&x, &d))| x == b && d == draw)
                        .map(|(i, _)| prior_at(i))
                        .sum::<f64>()
                };
                let mass = [0, 1].map(|b| [count(b, false), count(b, true)]);
                let (air, mid) = (mass[0][0] + mass[0][1], mass[1][0] + mass[1][1]);
                // Only the current aggressor owns this line pressure. Other
                // all-in seats keep their own prior, including earlier shoves.
                let pressure = if ctx.last_aggressor_seat == Some(seat.seat) {
                    ctx.line_pressure
                } else {
                    0.0
                };
                // Shoves that were called and held value are in the tabled
                // read already; pots the shove took uncontested are not.
                let pressure = if pressure < 0.0 {
                    pressure * shove_read::pressure_left(stats, ctx.street, over_wager)
                } else {
                    pressure
                };
                let shove = &history[last.expect("a shove has a last wager")];
                let raise = shove.amount.saturating_sub(shove.to_call_before);
                let effective = if Some(seat.seat) == ctx.last_aggressor_seat
                    && ctx.table.live_opponents(ctx.seat) == Some(1)
                {
                    raise.min(ctx.to_call.0.min(ctx.stack_chips))
                } else {
                    raise
                };
                let pot = u64::from(shove.pot_before) + u64::from(shove.to_call_before);
                let (air_share, mid_share) =
                    shove_bands(floor, pressure, f64::from(effective) / pot.max(1) as f64);
                let strong = 1.0
                    - if air > 0.0 { air_share } else { 0.0 }
                    - if mid > 0.0 { mid_share } else { 0.0 };
                // Within a band, the measured draw part goes to its strong
                // draws; a band with only one kind gives that kind everything.
                let part = |b: usize, draw: bool| {
                    let [plain, drawn] = mass[b];
                    let d = if plain <= 0.0 {
                        1.0
                    } else if drawn <= 0.0 {
                        0.0
                    } else {
                        floor.draws[b]
                    };
                    let (share, group) = if draw { (d, drawn) } else { (1.0 - d, plain) };
                    if group > 0.0 {
                        share / group
                    } else {
                        0.0
                    }
                };
                for (i, ((w, &b), &draw)) in
                    weights.iter_mut().zip(&bands).zip(&drawing).enumerate()
                {
                    let floor = match b {
                        0 if air > 0.0 => air_share * part(0, draw),
                        1 if mid > 0.0 => mid_share * part(1, draw),
                        _ => 0.0,
                    };
                    *w = strong * *w / total + floor * prior_at(i);
                }
            } else if total > 0.0 && ctx.street != Street::Preflop {
                let initial = prior
                    .as_ref()
                    .map_or(weights.len() as f64, |p| p.iter().sum());
                let doubt = MODEL_DOUBT * total / initial;
                for (i, w) in weights.iter_mut().enumerate() {
                    *w = *w * (1.0 - MODEL_DOUBT) + doubt * prior_at(i);
                }
            }
            // No action yet: a waiting player's range remains broad. Their current
            // contribution is contested, but no speculative future call is credited.
            combos
                .iter()
                .copied()
                .zip(weights)
                .filter(|(_, w)| *w > 0.0)
                .collect()
        })
        .collect();
    (pools, preflop_shove_width)
}

/// Narrow `weights` to the strongest `fraction` of their mass by made hand on
/// `board`. Equal made ranks receive the same range weight, strong draws keep
/// at least 55%, and every combo keeps a 4% floor.
pub(super) fn keep_strongest(
    combos: &[HoleCards],
    weights: &mut Vec<f64>,
    board: &BoardCards,
    fraction: f64,
) {
    apply_strength_evidence(combos, weights, board, fraction, false, 1.0);
}

/// Share of its weight a strong draw keeps at least.
const DRAW_KEEP: f64 = 0.55;

/// A fixed draw and air floor becomes a *larger* part of a narrowing
/// range. Keep less of those speculative hands on large opens this player
/// has repeatedly won when called. Leave the separate shove model alone.
pub(super) fn bet_residual(ctx: &DecisionContext<'_>, wager: &PublicAction) -> f64 {
    if opening_read::large_open(ctx, wager) && ctx.line_pressure.is_finite() {
        1.0 + ctx.line_pressure.clamp(-1.0, 0.0)
    } else {
        1.0
    }
}

pub(super) fn apply_strength_evidence(
    combos: &[HoleCards],
    weights: &mut Vec<f64>,
    board: &BoardCards,
    fraction: f64,
    folded: bool,
    residual: f64,
) {
    let be = engine::eval::board_eval(board);
    let mut ranked: Vec<_> = combos
        .iter()
        .enumerate()
        .map(|(i, h)| (i, engine::eval::rank_with_board(&be, h)))
        .collect();
    ranked.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
    let total: f64 = weights.iter().sum();
    let mut cumulative = 0.0;
    let mut next = weights.clone();
    let draw_keep = DRAW_KEEP * residual;
    let noise = 0.04 * residual;
    let mut begin = 0;
    while begin < ranked.len() {
        let mut end = begin + 1;
        while end < ranked.len() && ranked[end].1 == ranked[begin].1 {
            end += 1;
        }
        let group: f64 = ranked[begin..end].iter().map(|(i, _)| weights[*i]).sum();
        let share = ((fraction * total - cumulative) / group.max(1e-12)).clamp(0.0, 1.0);
        for &(i, _) in &ranked[begin..end] {
            // The draw floor only matters below it (NaN still takes the max).
            let draw =
                if (share.is_nan() || share < draw_keep) && draw_strength(combos[i], board) >= 8 {
                    draw_keep
                } else {
                    0.0
                };
            let continuing = share.max(draw);
            next[i] *= noise + (1.0 - noise) * if folded { 1.0 - continuing } else { continuing };
        }
        cumulative += group;
        begin = end;
    }
    *weights = next;
}

/// Opponent ranges prepared once for repeated [`sample_holes_into`] draws: each
/// pool's total and, when every weight is finite and non-negative, its running
/// sums for a binary search.
pub(super) struct HolePools<'a> {
    pools: &'a [Vec<(HoleCards, f64)>],
    totals: Vec<f64>,
    prefix: Vec<Option<Vec<f64>>>,
}

impl<'a> HolePools<'a> {
    pub(super) fn new(pools: &'a [Vec<(HoleCards, f64)>]) -> Self {
        let totals = pools
            .iter()
            .map(|p| p.iter().map(|(_, w)| w).sum())
            .collect();
        let prefix = pools
            .iter()
            .map(|p| {
                let mut sum = 0.0f64;
                let mut prefix = Vec::with_capacity(p.len());
                for &(_, w) in p {
                    if !(w.is_finite() && w >= 0.0) {
                        return None;
                    }
                    sum += w;
                    prefix.push(sum);
                }
                (sum.is_finite() && sum > 0.0).then_some(prefix)
            })
            .collect();
        Self {
            pools,
            totals,
            prefix,
        }
    }

    /// Replay the one draw made by `sample_holes_into` for a lone opponent.
    pub(super) fn draw_single(&self, unit: f64) -> Option<HoleCards> {
        let [pool] = self.pools else { return None };
        draw_hole(pool, self.prefix[0].as_deref(), unit * self.totals[0])
    }
}

/// The holding the linear walk `draw -= w` stops at (the first entry that
/// brings `draw` to or below zero), found by a binary search over the running
/// sums. The search answer is used only when it sits clear of a rigorous bound
/// on the rounding difference between the two summation orders; otherwise,
/// and for any pool without running sums, the walk itself decides. The result
/// is therefore always exactly the walk's.
fn draw_hole(pool: &[(HoleCards, f64)], prefix: Option<&[f64]>, draw: f64) -> Option<HoleCards> {
    if let Some(prefix) = prefix {
        let i = prefix.partition_point(|&sum| sum < draw);
        if let Some(&sum) = prefix.get(i) {
            // Sequential subtraction and the running sums each err by at most
            // (n + 1) unit roundoffs of (draw + total); 8x slack on top.
            let total = prefix[prefix.len() - 1];
            let bound =
                4.0 * (prefix.len() as f64 + 2.0) * f64::EPSILON * (draw.abs() + 2.0 * total);
            let reached = draw - sum < -bound;
            let not_before = i == 0 || draw - prefix[i - 1] > bound;
            if reached && not_before {
                return Some(pool[i].0);
            }
        }
    }
    let mut draw = draw;
    pool.iter().find_map(|(h, w)| {
        if *w <= 0.0 {
            return None;
        }
        draw -= w;
        (draw <= 0.0).then_some(*h)
    })
}

#[cfg(test)]
pub(super) fn sample_holes(pools: &HolePools<'_>, rng: &mut StdRng) -> Option<Vec<HoleCards>> {
    let mut result = Vec::with_capacity(pools.pools.len());
    sample_holes_into(pools, rng, &mut result).then_some(result)
}

/// Sample joint holdings by rejection of the ENTIRE independently drawn tuple.
/// Sequentially renormalizing later seats would bias conflicting narrow ranges.
/// Writes into `result`, a buffer the caller reuses across trials; `false`
/// when no tuple was drawn.
pub(super) fn sample_holes_into(
    pools: &HolePools<'_>,
    rng: &mut StdRng,
    result: &mut Vec<HoleCards>,
) -> bool {
    for _ in 0..64 {
        let mut used = 0;
        result.clear();
        for ((pool, total), prefix) in pools.pools.iter().zip(&pools.totals).zip(&pools.prefix) {
            let draw = rng.gen::<f64>() * total;
            let Some(h) = draw_hole(pool, prefix.as_deref(), draw) else {
                return false;
            };
            if used & mask(h) != 0 {
                break;
            }
            used |= mask(h);
            result.push(h);
        }
        if result.len() == pools.pools.len() {
            return true;
        }
    }
    false
}

/// Actual contributed layers, including uncalled refunds. Main-pot ties do not
/// award a token. Folded money funds pots but folded seats never win them.
pub(super) fn payouts(
    paid: &[u32],
    ranks: &[Option<HandRank>],
    ante: u32,
) -> (Vec<f64>, Option<usize>) {
    let mut levels = paid.to_vec();
    levels.sort_unstable();
    levels.dedup();
    let mut previous = 0;
    let mut result = vec![0.0; paid.len()];
    let mut main = None;
    let mut first = true;
    if ante > 0 {
        let best = ranks.iter().flatten().copied().max();
        let winners: Vec<_> = ranks
            .iter()
            .enumerate()
            .filter(|(_, r)| r.is_some() && **r == best)
            .map(|(i, _)| i)
            .collect();
        if !winners.is_empty() {
            for &i in &winners {
                result[i] += f64::from(ante) / winners.len() as f64;
            }
            main = (winners.len() == 1).then_some(winners[0]);
            first = false;
        }
    }
    for level in levels {
        if level == 0 {
            continue;
        }
        let contributors: Vec<_> = paid
            .iter()
            .enumerate()
            .filter(|(_, p)| **p >= level)
            .map(|(i, _)| i)
            .collect();
        let amount = f64::from(level - previous) * contributors.len() as f64;
        previous = level;
        if contributors.len() == 1 {
            result[contributors[0]] += amount;
            continue;
        }
        let best = contributors.iter().filter_map(|&i| ranks[i]).max();
        let winners: Vec<_> = contributors
            .iter()
            .copied()
            .filter(|&i| ranks[i].is_some() && ranks[i] == best)
            .collect();
        if winners.is_empty() {
            // Matches engine hand_side_pots: dead upper layers refund their
            // contributors, not a survivor who never funded that layer.
            for &i in &contributors {
                result[i] += amount / contributors.len() as f64;
            }
            continue;
        }
        for &i in &winners {
            result[i] += amount / winners.len() as f64;
        }
        if first {
            main = (winners.len() == 1).then_some(winners[0]);
            first = false;
        }
    }
    (result, main)
}

struct Forecast<'a> {
    public: &'a SquidPublic,
    outcomes: Vec<Vec<Outcome>>,
}

/// One sampled end of the squid round: final marks, and the transfer weight of
/// every roster seat then every banked holder, with their sum.
struct Outcome {
    marks: Vec<u32>,
    weights: Vec<u64>,
    sum: u64,
}
impl<'a> Forecast<'a> {
    fn new(p: &'a SquidPublic) -> Option<Self> {
        let n = p.seats.len();
        if !(2..=9).contains(&n)
            || n + p.banked.len() < 3
            || p.marks.len() != n
            || p.weights.len() != n
            || p.stacks.len() != n
            || p.remaining > 32
            || p.weights.iter().sum::<u32>() == 0
        {
            return None;
        }
        let mut outcomes = vec![];
        // Index n = chop; n+1 = sole winner outside the squid roster.
        for winner in 0..=n + 1 {
            let mut samples = vec![];
            for sample in 0..32 {
                let mut marks = p.marks.clone();
                let mut left = p.remaining;
                let mut award = p.next_award;
                if winner < n {
                    if p.blood {
                        let a = award.min(left);
                        marks[winner] += a;
                        left -= a;
                        award = 1;
                    } else {
                        marks[winner] = 1;
                    }
                }
                let mut rng = StdRng::seed_from_u64(0x5351_464f_5245 ^ sample);
                for _ in 0..128 {
                    if marks.iter().filter(|&&m| m == 0).count() <= 1 || (p.blood && left == 0) {
                        break;
                    }
                    let mut draw = rng.gen_range(0..p.weights.iter().sum::<u32>());
                    let i = p
                        .weights
                        .iter()
                        .position(|w| {
                            if draw < *w {
                                true
                            } else {
                                draw -= w;
                                false
                            }
                        })
                        .unwrap_or(0);
                    if p.blood {
                        let a = award.min(left);
                        marks[i] += a;
                        left -= a;
                        award = 1;
                    } else {
                        marks[i] = 1;
                    }
                }
                // No terminal result within the bounded horizon gives no credit.
                if marks.iter().filter(|&&m| m == 0).count() > 1 && (!p.blood || left > 0) {
                    marks.fill(1);
                }
                let weights: Vec<u64> = marks
                    .iter()
                    .map(|&m| {
                        if p.blood {
                            crate::squid_ledger::token_weight(m)
                        } else {
                            u64::from(m > 0)
                        }
                    })
                    .chain(p.banked.iter().map(|(marks, _)| {
                        if p.blood {
                            crate::squid_ledger::token_weight(*marks)
                        } else {
                            1
                        }
                    }))
                    .collect();
                let sum = weights.iter().sum::<u64>();
                samples.push(Outcome {
                    marks,
                    weights,
                    sum,
                });
            }
            outcomes.push(samples);
        }
        Some(Self {
            public: p,
            outcomes,
        })
    }
    fn value(&self, hero: u8, winner: Option<u8>, stacks: &[(u8, f64)]) -> f64 {
        let p = self.public;
        let Some(hero) = p.seats.iter().position(|s| *s == hero) else {
            return 0.0;
        };
        let winner = match winner {
            None => p.seats.len(),
            Some(seat) => p
                .seats
                .iter()
                .position(|s| *s == seat)
                .unwrap_or(p.seats.len() + 1),
        };
        let mut value = 0.0;
        // The post-hand balances every sample starts from.
        let start: Vec<u64> = p
            .seats
            .iter()
            .enumerate()
            .map(|(i, seat)| {
                stacks
                    .iter()
                    .find(|(s, _)| s == seat)
                    .map_or(u64::from(p.stacks[i]), |(_, v)| v.max(0.0) as u64)
            })
            .chain(p.banked.iter().map(|(_, stack)| u64::from(*stack)))
            .collect();
        let mut balances: Vec<u64> = Vec::with_capacity(start.len());
        for outcome in &self.outcomes[winner] {
            let (marks, weights, sum) = (&outcome.marks, &outcome.weights, outcome.sum);
            if sum == 0 {
                continue;
            }
            balances.clear();
            balances.extend_from_slice(&start);
            for (loser, &mark) in marks.iter().enumerate() {
                if mark != 0 {
                    continue;
                }
                let room = weights
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| **w > 0)
                    .map(|(i, w)| u64::from(u32::MAX).saturating_sub(balances[i]) / w)
                    .min()
                    .unwrap_or(0);
                // Every loser pays in full (gold-bean losers top up a shortfall).
                let funded = p.unit.min(room);
                for (i, w) in weights.iter().enumerate() {
                    balances[i] += funded * w;
                }
                if hero == loser {
                    value -= (funded * sum) as f64;
                } else {
                    value += (funded * weights[hero]) as f64;
                }
            }
        }

        // Future poker stacks are unknown: freeze the sampled post-hand balances
        // and discount continuation, but price a terminal award without haircut.
        let terminal = winner < p.seats.len()
            && (if p.blood {
                p.remaining <= p.next_award
                    || (p.marks[winner] == 0 && p.marks.iter().filter(|&&m| m == 0).count() == 2)
            } else {
                p.marks[winner] == 0 && p.marks.iter().filter(|&&m| m == 0).count() == 2
            });
        value / 32.0 * if terminal { 1.0 } else { 0.75 }
    }
}

/// Authored response for a waiting opponent, using the sampled holding and
/// only the board already visible. Never uses the sampled future runout.
fn continues(
    ctx: &DecisionContext<'_>,
    hole: HoleCards,
    cost: u32,
    pot: u32,
    rng: &mut StdRng,
) -> bool {
    if cost == 0 {
        return true;
    }
    let price = f64::from(cost) / (f64::from(pot) + f64::from(cost)).max(1.0);
    let probability = if ctx.street == Street::Preflop {
        class_mix_in_order(
            rfi_priority_order(OpenBucket::Button),
            (
                hole.card1.rank.max(hole.card2.rank),
                hole.card1.rank.min(hole.card2.rank),
                hole.card1.suit == hole.card2.suit,
            ),
            (0.34 - price * 0.55).clamp(0.04, 0.30) * 100.0,
        )
    } else {
        match made_hand_bucket(hole, ctx.board) {
            MadeHand::StraightFlushPlus | MadeHand::TripsPlus => 1.0,
            MadeHand::TwoPair => 0.90,
            MadeHand::OnePair => (1.0 - price * 1.8).clamp(0.10, 0.90),
            _ if draw_strength(hole, ctx.board) >= 8 && ctx.street != Street::River => {
                (1.0 - price * 2.0).clamp(0.0, 0.80)
            }
            _ => 0.02,
        }
    };
    rng.gen_bool(probability.clamp(0.0, 1.0))
}

pub(super) fn defend(
    ctx: &mut DecisionContext<'_>,
    model: &OpponentModel<'_>,
) -> Option<PlayerAction> {
    let public = ctx.all_in_public.as_ref()?;
    if ctx.to_call.0 == 0 || !ctx.table.is_known() || ctx.table.seats.len() > 9 {
        return None;
    }
    let mut seats = ctx.table.seats.to_vec();
    let mut current_bet = ctx.current_bet.0;
    let mut to_call = ctx.to_call.0;
    let mut pot = ctx.pot.0;
    // The short caller has no further decision. Keep the bettor's ordinary
    // range and actual contribution, including any excess for payouts to refund.
    let covered = AllInPublic::covered_call(ctx.street, ctx.seat, ctx.to_call, &seats);
    // A wager that leaves its bettor committed is priced as the all-in it is
    // about to become: one chip behind must not change the answer.
    let mut committed = None;
    if !covered
        && !seats
            .iter()
            .any(|s| s.seat != ctx.seat && !s.folded && s.all_in)
    {
        let bettor = mushroom::committed_bettor(ctx)?;
        let s = seats.iter_mut().find(|s| s.seat == bettor)?;
        let behind = std::mem::take(&mut s.stack);
        s.committed_this_street = s.committed_this_street.checked_add(behind)?;
        s.all_in = true;
        current_bet = current_bet.max(s.committed_this_street);
        to_call = current_bet.saturating_sub(ctx.committed_this_street.0);
        pot = pot.checked_add(behind)?;
        committed = Some((bettor, behind));
    }
    let seats = seats.as_slice();
    let hero = seats.iter().position(|s| s.seat == ctx.seat)?;
    let paid: Option<Vec<u32>> = seats
        .iter()
        .map(|s| {
            public
                .contributions
                .iter()
                .find(|(seat, _)| *seat == s.seat)
                .map(|(_, n)| {
                    *n + committed.map_or(0, |(b, behind)| if b == s.seat { behind } else { 0 })
                })
        })
        .collect();
    let mut paid = paid?;
    if paid.iter().map(|p| u64::from(*p)).sum::<u64>() != u64::from(pot) {
        return None;
    }
    let ante = if let Some((payer, amount)) = public.shared_ante {
        let i = seats.iter().position(|s| s.seat == payer)?;
        paid[i] = paid[i].checked_sub(amount)?;
        amount
    } else {
        0
    };
    let call = to_call.min(ctx.stack_chips);
    let mut called = paid.clone();
    called[hero] = called[hero].checked_add(call)?;
    let live: Vec<_> = seats
        .iter()
        .copied()
        .filter(|s| s.seat != ctx.seat && !s.folded)
        .collect();
    let forecast = public.squid.as_ref().and_then(Forecast::new);
    if covered {
        // Preserve the ordinary side-value policy if this estimator cannot
        // price the bounty or lacks the forecast for a live squid bonus.
        let mushrooms = public.mushrooms.as_ref().map_or(0.0, |m| {
            m.value(ctx.seat, Some(ctx.seat)) - m.value(ctx.seat, ctx.last_aggressor_seat)
        });
        if ctx.seven_deuce_bounty > 0.0
            || (forecast.is_none() && ctx.squid_defense.bonus > mushrooms)
        {
            return None;
        }
    }
    let known = ctx
        .board
        .iter()
        .fold(mask(ctx.hole), |m, c| m | card_bit(c));
    let deck: Vec<_> = Rank::ALL
        .iter()
        .flat_map(|&r| Suit::ALL.iter().map(move |&s| Card::new(r, s)))
        .filter(|c| known & card_bit(*c) == 0)
        .collect();
    let reach = preflop_blueprint::flop_reach(ctx);
    // Keep live seats first for settlement. Appended folded hands affect card
    // removal and runouts only. Reject the entire independently sampled deal
    // on a collision, including a collision with a folded player's cards.
    let mut dealt = live.clone();
    if reach.is_some() {
        dealt.extend(seats.iter().filter(|s| s.folded && s.seat != ctx.seat));
    }
    let (pools, preflop_shove_width) = pools(ctx, model, &dealt, &deck, reach.as_ref());
    if pools.iter().any(Vec::is_empty) {
        return None;
    }
    let mut rng = StdRng::seed_from_u64(0x414c_4c49_4e45_5632);
    let exact_river = ctx.street == Street::River
        && dealt.len() == 1
        && live.len() == 1
        && (live[0].all_in || covered);
    let mut sum = 0.0;
    let mut squid_sum = 0.0;
    let mut squares = 0.0;
    let mut total_weight = 0.0;
    let mut trials = 0;
    // Per-trial buffers, reset to the same starting values every trial.
    let mut ranks: Vec<Option<HandRank>> = Vec::with_capacity(seats.len());
    let mut call_paid: Vec<u32> = Vec::with_capacity(seats.len());
    let mut fold_paid: Vec<u32> = Vec::with_capacity(seats.len());
    let mut added: Vec<u32> = Vec::with_capacity(seats.len());
    let mut call_stacks: Vec<(u8, f64)> = Vec::with_capacity(seats.len());
    let mut fold_stacks: Vec<(u8, f64)> = Vec::with_capacity(seats.len());
    let mut evaluate =
        |holes: &[HoleCards], board: &BoardCards, weight: f64, rng: &mut StdRng| -> Option<()> {
            let be = engine::eval::board_eval(board);
            ranks.clear();
            ranks.resize(seats.len(), None);
            ranks[hero] = Some(engine::eval::rank_with_board(&be, &ctx.hole));
            call_paid.clear();
            call_paid.extend_from_slice(&called);
            fold_paid.clear();
            fold_paid.extend_from_slice(&paid);
            added.clear();
            added.resize(seats.len(), 0);
            for (s, h) in live.iter().zip(holes) {
                let i = seats.iter().position(|x| x.seat == s.seat)?;
                let cost = current_bet
                    .saturating_sub(s.committed_this_street)
                    .min(s.stack);
                if s.all_in || continues(ctx, *h, cost, pot, rng) {
                    ranks[i] = Some(engine::eval::rank_with_board(&be, h));
                    added[i] = cost;
                    call_paid[i] = call_paid[i].checked_add(cost)?;
                    fold_paid[i] = fold_paid[i].checked_add(cost)?;
                }
            }
            let (won, call_winner) = payouts(&call_paid, &ranks, ante);
            ranks[hero] = None;
            let (fold_won, fold_winner) = payouts(&fold_paid, &ranks, ante);
            let mut delta = won[hero] - f64::from(call) - fold_won[hero];
            if let Some(f) = &forecast {
                call_stacks.clear();
                call_stacks.extend(seats.iter().enumerate().map(|(i, s)| {
                    (
                        s.seat,
                        f64::from(s.stack)
                            - f64::from(added[i])
                            - if i == hero { f64::from(call) } else { 0.0 }
                            + won[i],
                    )
                }));
                fold_stacks.clear();
                fold_stacks.extend(seats.iter().enumerate().map(|(i, s)| {
                    (
                        s.seat,
                        f64::from(s.stack) - f64::from(added[i]) + fold_won[i],
                    )
                }));
                let squid_delta =
                    f.value(ctx.seat, call_winner.map(|i| seats[i].seat), &call_stacks)
                        - f.value(ctx.seat, fold_winner.map(|i| seats[i].seat), &fold_stacks);
                delta += squid_delta;
                squid_sum += weight * squid_delta;
            }
            if let Some(m) = &public.mushrooms {
                delta += m.value(ctx.seat, call_winner.map(|i| seats[i].seat))
                    - m.value(ctx.seat, fold_winner.map(|i| seats[i].seat));
            }
            total_weight += weight;
            sum += weight * delta;
            squares += weight * delta * delta;
            trials += 1;
            Some(())
        };
    if exact_river {
        // Settlement and squid depend on who wins or ties, so evaluate
        // each outcome once after summing every legal combo's weight.
        let board_eval = engine::eval::board_eval(ctx.board);
        let own_rank = engine::eval::rank_with_board(&board_eval, &ctx.hole);
        let mut outcomes = [None; 3];
        for &(hole, weight) in &pools[0] {
            let rank = engine::eval::rank_with_board(&board_eval, &hole);
            let index = usize::from(rank >= own_rank) + usize::from(rank > own_rank);
            let (_, mass) = outcomes[index].get_or_insert((hole, 0.0));
            *mass += weight;
        }
        for (hole, weight) in outcomes.into_iter().flatten() {
            evaluate(&[hole], ctx.board, weight, &mut rng)?;
        }
    } else {
        let sampling = HolePools::new(&pools);
        // Per-trial buffers, refilled in the same order every trial.
        let board_cards = ctx.board.all_cards();
        let mut holes = Vec::with_capacity(pools.len());
        let mut rest: Vec<Card> = Vec::with_capacity(deck.len());
        let mut cards: Vec<Card> = Vec::with_capacity(5);
        for _ in 0..512 {
            if !sample_holes_into(&sampling, &mut rng, &mut holes) {
                continue;
            }
            cards.clear();
            cards.extend_from_slice(&board_cards);
            if cards.len() < 5 {
                let used = holes.iter().fold(known, |m, h| m | mask(*h));
                rest.clear();
                rest.extend(deck.iter().copied().filter(|c| used & card_bit(*c) == 0));
                rest.shuffle(&mut rng);
                cards.extend(rest.iter().take(5 - cards.len()));
            }
            let board = BoardCards {
                flop: Some([cards[0], cards[1], cards[2]]),
                turn: Some(cards[3]),
                river: Some(cards[4]),
            };
            evaluate(&holes, &board, 1.0, &mut rng)?;
        }
    }
    if total_weight <= 0.0 || (!exact_river && trials < 384) {
        return None;
    }
    let mean = sum / total_weight;
    let variance = (squares / total_weight - mean * mean).max(0.0);
    let waiting = if covered {
        0
    } else {
        live.iter().filter(|s| !s.all_in && s.stack > 0).count()
    };
    // Sampling uncertainty plus future-action risk; never counts money in an
    // unreachable side pot. River/closed all-in decisions need no future margin.
    let margin = if exact_river {
        0.0
    } else {
        1.5 * (variance / f64::from(trials)).sqrt() + f64::from(call) * 0.02 * waiting as f64
    };
    if committed.is_some() && mean < margin {
        // Not worth the whole stack; the ordinary strategy answers the wager.
        return None;
    }
    ctx.all_in_evidence = Some(AllInEvidence {
        trials: if exact_river {
            pools[0].len() as u32
        } else {
            trials
        },
        blueprint_reach: reach.is_some(),
        exact_river,
        call_minus_fold: mean,
        squid_call_minus_fold: forecast.as_ref().map(|_| squid_sum / total_weight),
        preflop_shove_width,
        margin,
    });
    Some(if committed.is_some() && ctx.can_raise {
        PlayerAction::AllIn
    } else if mean >= margin {
        call_or_all_in(ctx)
    } else {
        PlayerAction::Fold
    })
}

#[cfg(test)]
mod reach_tests {
    use super::*;
    use crate::bot::preflop_blueprint::snapshot_with;
    use engine::{GameHand, PlayerId, PokerRng};

    fn act(game: &mut GameHand, a: PlayerAction) {
        game.apply_action(game.snapshot().current_actor.unwrap(), a)
            .unwrap();
    }

    #[test]
    fn a_covering_bet_closes_only_a_heads_up_postflop_call() {
        let mut players = [0, 1, 2].map(|seat| SeatPublic {
            seat,
            stack: 100,
            committed_this_street: if seat == 1 { 140 } else { 40 },
            all_in: false,
            folded: seat == 2,
        });
        let covered =
            |street, seats: &[SeatPublic]| AllInPublic::covered_call(street, 0, Chips(100), seats);
        assert!(covered(Street::Flop, &players));
        assert!(covered(Street::Turn, &players));
        assert!(!covered(Street::Preflop, &players));
        assert!(covered(Street::River, &players));
        players[0].stack += 1;
        assert!(!covered(Street::Turn, &players));
        players[0].stack -= 1;
        players[2].folded = false;
        assert!(!covered(Street::Turn, &players));
        players[1].all_in = true;
        players[1].stack = 0;
        assert!(!covered(Street::Turn, &players[..2]));
    }

    #[test]
    fn covered_turn_call_refunds_the_excess_and_has_no_waiting_player() {
        use crate::bot::shark::tests::opening;
        // A 209k stack facing an ordinary 1,144k bet into 762k, including 94k
        // of dead money. A royal flush makes the chip EV and variance exact.
        let seats = [0, 1, 2].map(|seat| SeatPublic {
            seat,
            stack: if seat == 0 { 209000 } else { 2893000 },
            committed_this_street: if seat == 1 { 1144000 } else { 0 },
            all_in: false,
            folded: seat == 2,
        });
        let card = |s| engine::card::parse_card(s).unwrap();
        let board = BoardCards {
            flop: Some([card("Qs"), card("Js"), card("Ts")]),
            turn: Some(card("2d")),
            river: None,
        };
        let mut rng = StdRng::seed_from_u64(1);
        let mut ctx = opening(&mut rng, &board, &seats);
        ctx.street = Street::Turn;
        ctx.plain_cash = false;
        ctx.last_aggressor_seat = Some(1);
        ctx.big_blind = 4000;
        ctx.stack_chips = seats[0].stack;
        ctx.current_bet = Chips(1144000);
        ctx.to_call = ctx.current_bet;
        ctx.pot = Chips(1906000);
        ctx.hole = HoleCards::new(card("As"), card("Ks"));
        ctx.all_in_public = Some(AllInPublic {
            contributions: vec![(0, 334000), (1, 1478000), (2, 94000)],
            shared_ante: None,
            mushrooms: None,
            squid: None,
        });
        let stats = std::collections::HashMap::new();
        let model = OpponentModel::new(&stats);
        assert_eq!(defend(&mut ctx, &model), Some(PlayerAction::AllIn));
        let ev = ctx.all_in_evidence.take().unwrap();
        assert_eq!(ev.call_minus_fold, 971000.0);
        assert_eq!(ev.margin, 0.0);

        // Unsupported side value stays with the ordinary defence.
        ctx.hole = HoleCards::new(card("7s"), card("2c"));
        ctx.seven_deuce_bounty = 80000.0;
        assert_eq!(defend(&mut ctx, &model), None);
        ctx.seven_deuce_bounty = 0.0;
        ctx.squid_defense.bonus = 40000.0;
        assert_eq!(defend(&mut ctx, &model), None);
        assert!(ctx.all_in_evidence.is_none());
    }

    /// Production, 2026-12-18 to 22: heads-up on the river the bots folded
    /// to wagers that covered them at a 28% price with hands that won 34% of
    /// the time, while their answers to real all-ins of the same size were
    /// sound. The two are one decision.
    #[test]
    fn a_covering_river_bet_is_priced_as_the_all_in_it_is() {
        use crate::bot::shark::tests::opening;
        fn card(s: &str) -> Card {
            engine::card::parse_card(s).unwrap()
        }
        let board = BoardCards {
            flop: Some([card("Ks"), card("9d"), card("4c")]),
            turn: Some(card("7h")),
            river: Some(card("2s")),
        };
        let stats = std::collections::HashMap::new();
        let model = OpponentModel::new(&stats);
        // 100 in the middle, 200 behind. The bettor shoves exactly 200, or
        // bets 500 with 1,000 more behind.
        let answer = |wager: u32, behind: u32, hole: [&str; 2]| {
            let seats = [0, 1].map(|seat| SeatPublic {
                seat,
                stack: if seat == 0 { 200 } else { behind },
                committed_this_street: if seat == 0 { 0 } else { wager },
                all_in: seat == 1 && behind == 0,
                folded: false,
            });
            let history = [PublicAction {
                street: Street::River,
                seat: 1,
                action: if behind == 0 {
                    PlayerAction::AllIn
                } else {
                    PlayerAction::Raise {
                        amount: Chips(wager),
                    }
                },
                increased_bet: true,
                full_raise: true,
                amount: wager,
                committed_to: wager,
                to_call_before: 0,
                pot_before: 100,
            }];
            let mut rng = StdRng::seed_from_u64(1);
            let mut ctx = opening(&mut rng, &board, &seats);
            ctx.hole = HoleCards::new(card(hole[0]), card(hole[1]));
            ctx.last_aggressor_seat = Some(1);
            ctx.public_history = Some(&history);
            ctx.can_raise = false;
            ctx.current_bet = Chips(wager);
            ctx.to_call = Chips(wager);
            ctx.pot = Chips(100 + wager);
            ctx.all_in_public = Some(AllInPublic {
                contributions: vec![(0, 50), (1, 50 + wager)],
                shared_ante: None,
                mushrooms: None,
                squid: None,
            });
            let action = defend(&mut ctx, &model);
            let evidence = ctx.all_in_evidence.unwrap();
            assert!(evidence.exact_river && evidence.margin == 0.0);
            (action, evidence.call_minus_fold)
        };
        for hole in [["Kd", "Qd"], ["9s", "8s"], ["Ad", "Jd"]] {
            assert_eq!(answer(500, 1000, hole), answer(200, 0, hole), "{hole:?}");
        }
        // A shove of twice the pot holds the same share of weaker hands as a
        // small one, so top pair calls it. Ace high still folds.
        assert!(answer(200, 0, ["Kd", "Qd"]).1 > 0.0);
        assert!(answer(200, 0, ["Ad", "Jd"]).1 < 0.0);
    }

    #[test]
    fn mushroom_open_shove_defence_learns_across_tables() {
        use engine::PlayerAction::*;
        let user = uuid::Uuid::new_v4();
        // Six-handed 200/400/800 public prefix. A8o in the straddle.
        let stacks = [216372, 95276, 156916, 98800, 85000, 73336];
        let mut game = GameHand::new_with_rng(
            stacks
                .into_iter()
                .enumerate()
                .map(|(seat, stack)| (PlayerId(seat as u64), Chips(stack), seat as u8))
                .collect(),
            5,
            Chips(400),
            Chips(200),
            PokerRng::from_seed_bytes([53; 32]),
        )
        .with_forced_straddle(Chips(800));
        game.start().unwrap();
        for a in [Call, Fold, Call, AllIn, Fold] {
            act(&mut game, a);
        }
        let facts = game.street_action_facts(Street::Preflop);
        let read = |id, mushroom_sb, squid| {
            adapt::facing_pressure(
                |line, owner| adapt::player_pressure(BotPersona::Shark, true, squid, line, owner),
                Street::Preflop,
                &facts,
                (200, 400),
                156116,
                false,
                |_| {
                    Some(adapt::Bettor {
                        user: Some(id),
                        mushroom_sb,
                        ..Default::default()
                    })
                },
            )
        };
        let decide = |pressure, cards: [i16; 2]| {
            snapshot_with(
                &game,
                |_| {},
                |ctx| {
                    ctx.big_blind = 400;
                    ctx.has_straddle = true;
                    ctx.last_aggressor_seat = Some(0);
                    ctx.plain_cash = false;
                    ctx.line_pressure = pressure;
                    let [a, b] = cards.map(|n| crate::persist::card_from_code(n).unwrap());
                    ctx.hole = HoleCards::new(a, b);
                    ctx.all_in_public = Some(AllInPublic {
                        contributions: ctx
                            .table
                            .seats
                            .iter()
                            .map(|s| (s.seat, s.committed_this_street))
                            .collect(),
                        shared_ante: None,
                        mushrooms: Some(MushroomPublic {
                            small_blind: 0,
                            planted: (0..6)
                                .map(|i| (i, if i == 5 { 8000 } else { 4000 }))
                                .collect(),
                        }),
                        squid: Some(SquidPublic {
                            blood: false,
                            unit: 4000,
                            seats: (0..6).collect(),
                            marks: vec![0; 6],
                            weights: vec![1; 6],
                            remaining: 5,
                            next_award: 1,
                            stacks: ctx.table.seats.iter().map(|s| s.stack).collect(),
                            banked: vec![],
                        }),
                    });
                    let action = defend(ctx, &OpponentModel::new(&Default::default())).unwrap();
                    (
                        action,
                        ctx.all_in_evidence.unwrap().preflop_shove_width.unwrap(),
                    )
                },
            )
        };
        // Repeat the same public line to isolate learning from changes in
        // cards, stacks and table state. No opponent cards are observed.
        let mut settled = game.clone();
        for _ in 0..3 {
            act(&mut settled, Fold);
        }
        let streets = [(
            Street::Preflop,
            settled.street_action_facts(Street::Preflop),
        )];
        let dealt = [0, 1, 2, 3, 4, 5].map(PlayerId);
        for n in 1..=7 {
            adapt::observe_hand(
                true,
                (200, 400),
                &streets,
                &dealt,
                |p| (p != PlayerId(0)).then_some(true),
                [adapt::HumanResult {
                    player: PlayerId(0),
                    user,
                    start: stacks[0],
                    end: i64::from(stacks[0] + 2800),
                    awarded: stacks[0] + 2800,
                    luck: 0.0,
                    token: 0.0,
                    mushroom_prize: 24000,
                    bluff: false,
                    shown: None,
                }],
                [],
            );
            if n == 1 {
                assert_eq!(read(user, true, true), 0.0);
                let raw = crate::bot_adapt::personal_pressure(
                    crate::bot_adapt::Game::HoldemSquid,
                    true,
                    224,
                    user,
                );
                // Only 156,916 of the shove can be matched, including the straddle.
                assert!((raw - 0.15 * 26800.0 / 156916.0).abs() < 0.00001, "{raw}");
            }
        }
        let pressure = read(user, true, true);
        assert!(pressure > 0.25, "{pressure}");
        assert_eq!(read(user, false, true), 0.0);
        assert_eq!(read(user, true, false), 0.0);
        assert_eq!(read(uuid::Uuid::new_v4(), true, true), 0.0);
        // Hold the price and side game fixed. The call commits the
        // straddler's remaining stack. A weak hand must still fold.
        let (cold, prior) = decide(0.0, [49, 33]); // AT suited
        let (adapted, width) = decide(pressure, [49, 33]);
        assert_eq!((cold, adapted), (Fold, AllIn));
        assert!(width > prior);
        assert_eq!(decide(pressure, [0, 21]).0, Fold); // 72 offsuit
        assert_eq!(decide(pressure, [48, 26]).0, Fold); // A8 offsuit
    }

    // Public action prefixes from four six-handed straddled pots. Only the
    // caller's cards are supplied. No runout or opposing hand is an input.
    #[test]
    fn deep_preflop_shove_replays() {
        use engine::PlayerAction::*;
        let raise = |n| Raise { amount: Chips(n) };
        for (
            dealer,
            stacks,
            actions,
            hole,
            marks,
            weights,
            call,
            bucket,
            recent,
            width,
            expected,
        ) in [
            (
                5,
                [70679, 80844, 112795, 55916, 112795, 81766],
                vec![Call, raise(950), Fold, AllIn, Fold, Fold, Fold],
                [16, 17],
                [0, 1, 2, 0, 0, 2],
                [4, 5, 5, 4, 4, 5],
                69729,
                27,
                0xa000_0080,
                0.06,
                Fold,
            ),
            (
                4,
                [194441, 85128, 107161, 75518, 13200, 39347],
                vec![raise(800), Call, Fold, AllIn, AllIn, Fold],
                [39, 38],
                [2, 2, 0, 0, 0, 1],
                [7, 8, 6, 6, 5, 6],
                106361,
                43,
                64,
                0.06,
                Call,
            ),
            (
                2,
                [215568, 38700, 66482, 157816, 100718, 218816],
                vec![
                    Call,
                    Call,
                    Fold,
                    Call,
                    raise(1300),
                    raise(9100),
                    AllIn,
                    Fold,
                    Fold,
                ],
                [39, 36],
                [2, 0, 0, 0, 0, 1],
                [5, 6, 6, 5, 5, 8],
                99418,
                47,
                5,
                0.035,
                Fold,
            ),
            (
                4,
                [90734, 110150, 74882, 178116, 101318, 178116],
                vec![
                    Fold,
                    Call,
                    Fold,
                    Call,
                    raise(2800),
                    raise(16800),
                    Fold,
                    Fold,
                    AllIn,
                ],
                [49, 44],
                [0, 0, 1, 2, 1, 1],
                [3, 6, 6, 5, 5, 7],
                73934,
                47,
                5,
                0.035,
                Call,
            ),
        ] {
            let mut game = GameHand::new_with_rng(
                stacks
                    .iter()
                    .enumerate()
                    .map(|(i, &n)| (PlayerId(i as u64), Chips(n), i as u8))
                    .collect(),
                dealer,
                Chips(200),
                Chips(100),
                PokerRng::from_seed_bytes([53; 32]),
            )
            .with_forced_straddle(Chips(400));
            game.start().unwrap();
            for action in actions {
                act(&mut game, action);
            }
            snapshot_with(
                &game,
                |_| {},
                |ctx| {
                    assert_eq!(ctx.to_call.0.min(ctx.stack_chips), call);
                    ctx.big_blind = 200;
                    ctx.has_straddle = true;
                    ctx.last_aggressor_seat = Some(0);
                    ctx.plain_cash = false;
                    let [a, b] = hole.map(|n| crate::persist::card_from_code(n).unwrap());
                    ctx.hole = HoleCards::new(a, b);
                    ctx.all_in_public = Some(AllInPublic {
                        contributions: ctx
                            .table
                            .seats
                            .iter()
                            .map(|s| (s.seat, s.committed_this_street))
                            .collect(),
                        shared_ante: None,
                        mushrooms: Some(MushroomPublic {
                            small_blind: ctx.sb_seat,
                            planted: (0..6)
                                .map(|i| (i, if i == dealer as u8 { 4000 } else { 2000 }))
                                .collect(),
                        }),
                        squid: Some(SquidPublic {
                            blood: true,
                            unit: 1000,
                            seats: (0..6).collect(),
                            marks: marks.to_vec(),
                            weights: weights.to_vec(),
                            remaining: 9 - marks.iter().sum::<u32>(),
                            next_award: 1,
                            stacks: ctx.table.seats.iter().map(|s| s.stack).collect(),
                            banked: vec![],
                        }),
                    });
                    // Snapshot of the matched 32-opportunity windows. Compare
                    // the neutral read at play, the later value-heavy 4-bet
                    // read after the single-result deduction, and a habitual
                    // shover in the same spot.
                    let mut player = OpponentStats::default();
                    let later = if bucket == 27 { 0.0 } else { -0.0621 };
                    for (bits, pressure) in [(recent, 0.0), (recent, later), (u32::MAX, 0.0)] {
                        player.all_in_reads[bucket / 32][bucket % 32] = ShoveRead {
                            opportunities: 32,
                            recent: bits,
                        };
                        let stats = std::collections::HashMap::from([(0, player)]);
                        ctx.line_pressure = pressure;
                        ctx.all_in_evidence = None;
                        let decision = table_decision(ctx, Some(&OpponentModel::new(&stats))).0;
                        let e = ctx.all_in_evidence.unwrap();
                        let range = e.preflop_shove_width.unwrap();
                        if bits == u32::MAX {
                            assert!(range > 0.8);
                            assert_eq!(decision, Call, "{call} {e:?}");
                        } else {
                            assert_eq!(range, adapt::range_width(width, pressure));
                            assert_eq!(decision, expected, "{call} {e:?}");
                        }
                    }
                },
            );
        }
    }

    #[test]
    fn deep_preflop_shove_reports_the_learned_range_and_squid_value() {
        let stacks = [7_734_000, 7_669_000, 4_069_000];
        let mut game = GameHand::new_with_rng(
            stacks
                .into_iter()
                .enumerate()
                .map(|(seat, stack)| (PlayerId(seat as u64), Chips(stack), seat as u8))
                .collect(),
            0,
            Chips(10_000),
            Chips(5_000),
            PokerRng::from_seed_bytes([53; 32]),
        );
        game.start().unwrap();
        assert_eq!(game.snapshot().current_actor, Some(PlayerId(0)));
        act(&mut game, PlayerAction::AllIn);
        snapshot_with(
            &game,
            |_| {},
            |ctx| {
                ctx.big_blind = 10_000;
                ctx.last_aggressor_seat = Some(0);
                ctx.all_in_public = Some(AllInPublic {
                    contributions: ctx
                        .table
                        .seats
                        .iter()
                        .map(|s| (s.seat, stacks[usize::from(s.seat)] - s.stack))
                        .collect(),
                    shared_ante: None,
                    mushrooms: None,
                    squid: Some(SquidPublic {
                        blood: true,
                        unit: 100_000,
                        seats: vec![0, 1, 2],
                        marks: vec![5, 0, 0],
                        weights: vec![28, 4, 2],
                        remaining: 1,
                        next_award: 1,
                        stacks: ctx.table.seats.iter().map(|s| s.stack).collect(),
                        banked: vec![],
                    }),
                });
                let mut human = OpponentStats::default();
                let bucket =
                    all_in_context(Street::Preflop, stacks[0], ctx.big_blind, false, 0, [])
                        .unwrap();
                let read = &mut human.all_in_reads[bucket / 32][bucket % 32];
                for was_shove in (0..32).map(|i| i < 29) {
                    read.observe(was_shove);
                }
                let expected = read.lower_frequency(4);
                let stats = std::collections::HashMap::from([(0, human)]);
                assert!(defend(ctx, &OpponentModel::new(&stats)).is_some());
                let evidence = ctx.all_in_evidence.unwrap();
                assert_eq!(evidence.preflop_shove_width, expected);
                assert!(evidence.squid_call_minus_fold.unwrap().is_finite());
                ctx.public_history = None;
                ctx.all_in_evidence = None;
                assert!(defend(ctx, &OpponentModel::new(&stats)).is_some());
                assert!(ctx.all_in_evidence.unwrap().preflop_shove_width.is_none());
            },
        );
    }

    #[test]
    fn turn_barrel_replay() {
        use engine::PlayerAction::*;
        // Public prefixes only. No shover cards, river, personal stats or squid forecast.
        // Cases 1 and 3 have folds behind the shove. Case 2 is heads-up throughout.
        static BOARDS: std::sync::LazyLock<[BoardCards; 7]> = std::sync::LazyLock::new(|| {
            [
                [32, 42, 50, 29],
                [34, 21, 8, 20],
                [21, 30, 32, 41],
                [43, 49, 50, 39],
                [13, 1, 45, 10],
                [10, 5, 0, 40],
                [27, 2, 39, 32],
            ]
            .map(|codes| {
                let [a, b, c, d] = codes.map(|n| crate::persist::card_from_code(n).unwrap());
                BoardCards {
                    flop: Some([a, b, c]),
                    turn: Some(d),
                    river: None,
                }
            })
        });
        let bet = |n| Raise { amount: Chips(n) };
        for (dealer, stacks, board, hole, seat, price, expected, actions) in [
            (
                4,
                [309700, 165734, 66732, 321834, 101000, 417401],
                &BOARDS[0],
                [43, 35],
                5,
                284700,
                Fold,
                vec![
                    bet(1600),
                    Call,
                    bet(6400),
                    Call,
                    Call,
                    Fold,
                    Call,
                    Fold,
                    Check,
                    bet(18600),
                    Fold,
                    Call,
                    Call,
                    Check,
                    AllIn,
                    Fold,
                ],
            ),
            (
                0,
                [670054, 280492, 95974, 57131, 74000, 176138],
                &BOARDS[1],
                [16, 18],
                5,
                140938,
                Fold,
                vec![
                    Call,
                    bet(1900),
                    bet(11000),
                    Fold,
                    Fold,
                    Fold,
                    Fold,
                    Call,
                    Check,
                    bet(24200),
                    Call,
                    Check,
                    AllIn,
                ],
            ),
            (
                3,
                [166833, 171575, 73400, 69100, 383600, 51092],
                &BOARDS[2],
                [2, 35],
                4,
                153533,
                Fold,
                vec![
                    Call,
                    bet(1900),
                    Call,
                    Call,
                    Call,
                    Call,
                    Call,
                    Check,
                    Check,
                    bet(11400),
                    Fold,
                    Call,
                    Call,
                    Call,
                    Fold,
                    Check,
                    AllIn,
                    Fold,
                    Fold,
                ],
            ),
            (
                1,
                [170267, 36267, 46800, 84150, 86296, 207732],
                &BOARDS[3],
                [15, 40],
                4,
                72096,
                AllIn,
                vec![
                    bet(1600),
                    bet(4600),
                    Call,
                    Fold,
                    Fold,
                    Call,
                    Call,
                    Check,
                    Check,
                    bet(9600),
                    Fold,
                    Call,
                    Fold,
                    Check,
                    AllIn,
                ],
            ),
            (
                1,
                [100200, 71800, 75600, 75200, 99200, 70000],
                &BOARDS[4],
                [37, 3],
                2,
                63800,
                AllIn,
                vec![
                    bet(1600),
                    Call,
                    Fold,
                    Call,
                    Fold,
                    Call,
                    Check,
                    Check,
                    Check,
                    bet(10200),
                    Call,
                    Fold,
                    Fold,
                    Check,
                    AllIn,
                ],
            ),
            (
                5,
                [165550, 100150, 197500, 50950, 193900, 239150],
                &BOARDS[5],
                [49, 39],
                2,
                141750,
                Fold,
                vec![
                    Call,
                    Call,
                    Call,
                    bet(7400),
                    Call,
                    Call,
                    Fold,
                    Fold,
                    Fold,
                    bet(16400),
                    Fold,
                    Call,
                    AllIn,
                ],
            ),
            (
                4,
                [159800, 100950, 198300, 58950, 184150, 245050],
                &BOARDS[6],
                [29, 35],
                4,
                124200,
                Call,
                vec![
                    Call,
                    bet(1900),
                    Call,
                    Call,
                    bet(8000),
                    Fold,
                    Fold,
                    Call,
                    Call,
                    Fold,
                    bet(27600),
                    Fold,
                    Call,
                    AllIn,
                ],
            ),
        ] {
            let mut game = GameHand::new_with_rng(
                stacks
                    .into_iter()
                    .enumerate()
                    .map(|(i, n)| (PlayerId(i as u64), Chips(n), i as u8))
                    .collect(),
                dealer,
                Chips(400),
                Chips(200),
                PokerRng::from_seed_bytes([53; 32]),
            )
            .with_forced_straddle(Chips(800));
            game.start().unwrap();
            for action in actions {
                act(&mut game, action);
            }
            let card = |n| crate::persist::card_from_code(n).unwrap();
            snapshot_with(
                &game,
                |_| {},
                |ctx| {
                    assert_eq!(ctx.seat, seat);
                    assert_eq!(ctx.to_call.0.min(ctx.stack_chips), price);
                    ctx.big_blind = 400;
                    ctx.has_straddle = true;
                    ctx.last_aggressor_seat = Some(0);
                    ctx.plain_cash = false;
                    ctx.board = board;
                    ctx.hole = HoleCards::new(card(hole[0]), card(hole[1]));
                    ctx.all_in_public = Some(AllInPublic {
                        contributions: ctx
                            .table
                            .seats
                            .iter()
                            .map(|s| (s.seat, stacks[usize::from(s.seat)] - s.stack))
                            .collect(),
                        shared_ante: None,
                        mushrooms: Some(MushroomPublic {
                            small_blind: ctx.sb_seat,
                            planted: (0..6)
                                .map(|i| (i, if i == dealer as u8 { 8000 } else { 4000 }))
                                .collect(),
                        }),
                        squid: None,
                    });
                    let stats = std::collections::HashMap::new();
                    let decision = defend(ctx, &OpponentModel::new(&stats));
                    assert_eq!(decision, Some(expected), "call price {price}");
                },
            );
        }
    }

    #[test]
    fn deep_river_overbet_replay_folds_ace_high_and_calls_two_pair_and_the_nuts() {
        use engine::PlayerAction::*;

        // Nine dealt seats, two remaining after a flop raise and turn bet.
        let stacks = [
            3399198, 2626198, 5759102, 4429702, 3275195, 938175, 4889936, 782972, 3388657,
        ];
        let mut game = GameHand::new_with_rng(
            stacks
                .into_iter()
                .enumerate()
                .map(|(seat, stack)| (PlayerId(seat as u64), Chips(stack), seat as u8))
                .collect(),
            8,
            Chips(4000),
            Chips(2000),
            PokerRng::from_seed_bytes([53; 32]),
        );
        game.start().unwrap();
        for (seat, action) in [
            (2, Call),
            (3, Call),
            (4, Fold),
            (
                5,
                Raise {
                    amount: Chips(11000),
                },
            ),
            (6, Fold),
            (7, Call),
            (8, Call),
            (0, Call),
            (1, Call),
            (2, Fold),
            (3, Call),
            (
                0,
                Raise {
                    amount: Chips(46000),
                },
            ),
            (1, Fold),
            (
                3,
                Raise {
                    amount: Chips(149500),
                },
            ),
            (5, Fold),
            (7, Fold),
            (8, Call),
            (0, Call),
            (0, Check),
            (
                3,
                Raise {
                    amount: Chips(345667),
                },
            ),
            (8, Fold),
            (0, Call),
            (0, AllIn),
        ] {
            assert_eq!(game.snapshot().current_actor, Some(PlayerId(seat)));
            act(&mut game, action);
        }
        assert_eq!(game.snapshot().current_actor, Some(PlayerId(3)));
        static BOARD: BoardCards = BoardCards {
            flop: Some([
                Card::new(Rank::King, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Clubs),
            ]),
            turn: Some(Card::new(Rank::Two, Suit::Hearts)),
            river: Some(Card::new(Rank::Jack, Suit::Clubs)),
        };
        snapshot_with(
            &game,
            |_| {},
            |ctx| {
                let public = AllInPublic {
                    contributions: ctx
                        .table
                        .seats
                        .iter()
                        .map(|s| (s.seat, stacks[usize::from(s.seat)] - s.stack))
                        .collect(),
                    shared_ante: None,
                    mushrooms: None,
                    squid: Some(SquidPublic {
                        blood: true,
                        unit: 40_000,
                        seats: (0..9).collect(),
                        marks: vec![2, 0, 2, 0, 2, 0, 1, 0, 2],
                        weights: vec![6, 6, 4, 5, 7, 5, 5, 6, 6],
                        remaining: 4,
                        next_award: 1,
                        stacks: ctx.table.seats.iter().map(|s| s.stack).collect(),
                        banked: vec![],
                    }),
                };
                ctx.board = &BOARD;
                ctx.plain_cash = false;
                ctx.big_blind = 4000;
                ctx.last_aggressor_seat = Some(0);
                ctx.all_in_public = Some(public);
                ctx.hole = HoleCards::new(
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Three, Suit::Spades),
                );
                assert_eq!(ctx.to_call.0, 2_893_031);
                let stats = std::collections::HashMap::new();
                let model = OpponentModel::new(&stats);
                let decision = defend(ctx, &model);
                let evidence = ctx.all_in_evidence.unwrap();
                assert!(evidence.exact_river && evidence.trials == 990);
                assert_eq!(decision, Some(Fold), "{evidence:?}");
                assert!(evidence.call_minus_fold < 0.0);
                assert!(evidence.squid_call_minus_fold.unwrap().is_finite());
                assert!(evidence.preflop_shove_width.is_none());
                // Two pair beats the weaker two bands, which hold most river
                // shoves of every size and depth.
                ctx.hole = HoleCards::new(
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                );
                assert_eq!(defend(ctx, &model), Some(Call));
                ctx.hole = HoleCards::new(
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Clubs),
                );
                assert_eq!(defend(ctx, &model), Some(Call));
                let squid = ctx.all_in_public.as_mut().unwrap().squid.as_mut().unwrap();
                squid.marks.fill(0);
                squid.marks[0] = 5;
                squid.remaining = 1;
                assert_eq!(defend(ctx, &model), Some(Call));
                // With the nuts, calling earns one unit from each of seven
                // losers. Folding pays 6 × 3 units to the six-mark winner.
                let delta = ctx.all_in_evidence.unwrap().squid_call_minus_fold.unwrap();
                assert!((delta - 25.0 * 40_000.0).abs() < 1e-6, "{delta}");
            },
        );
    }

    #[test]
    fn a_postflop_fold_changes_the_dead_card_distribution_at_its_actual_price() {
        let mut game = GameHand::new_with_rng(
            (0..3)
                .map(|seat| (PlayerId(u64::from(seat)), Chips(1000), seat))
                .collect(),
            0,
            Chips(10),
            Chips(5),
            PokerRng::from_seed_bytes([27; 32]),
        );
        game.start().unwrap();
        act(&mut game, PlayerAction::Raise { amount: Chips(25) });
        act(&mut game, PlayerAction::Call);
        act(&mut game, PlayerAction::Call);
        for _ in 0..3 {
            act(&mut game, PlayerAction::Check);
        }
        act(&mut game, PlayerAction::AllIn);
        act(&mut game, PlayerAction::Fold);
        snapshot_with(
            &game,
            |_| {},
            |ctx| {
                let reach = preflop_blueprint::flop_reach(ctx).unwrap();
                let folder = ctx.table.seats.iter().find(|p| p.folded).copied().unwrap();
                let known = ctx
                    .board
                    .all_cards()
                    .into_iter()
                    .fold(mask(ctx.hole), |m, c| m | card_bit(c));
                let deck = terminal::unseen_cards(known);
                let stats = std::collections::HashMap::new();
                let (actual, _) = pools(
                    ctx,
                    &OpponentModel::new(&stats),
                    &[folder],
                    &deck,
                    Some(&reach),
                );
                let eval = engine::eval::board_eval(ctx.board);
                let mut ranks: Vec<_> = actual[0]
                    .iter()
                    .map(|(h, w)| {
                        (
                            engine::eval::rank_with_board(&eval, h),
                            w / reach.weight(folder.seat, *h).unwrap(),
                        )
                    })
                    .collect();
                ranks.sort_unstable_by_key(|&(r, _)| r);
                assert!(ranks.first().unwrap().1 > ranks.last().unwrap().1);
            },
        );
    }

    #[test]
    fn flop_folder_likelihood_survives_new_public_cards_and_private_blockers() {
        let mut game = GameHand::new_with_rng(
            (0..3)
                .map(|s| (PlayerId(u64::from(s)), Chips(1000), s))
                .collect(),
            0,
            Chips(10),
            Chips(5),
            PokerRng::from_seed_bytes([19; 32]),
        );
        game.start().unwrap();
        act(&mut game, PlayerAction::Raise { amount: Chips(25) });
        act(&mut game, PlayerAction::Call);
        act(&mut game, PlayerAction::Call);
        act(&mut game, PlayerAction::Check);
        act(&mut game, PlayerAction::Raise { amount: Chips(40) });
        act(&mut game, PlayerAction::Fold);
        let weights = |game: &GameHand, alternate: bool| {
            snapshot_with(
                game,
                |_| {},
                |ctx| {
                    let reach = preflop_blueprint::flop_reach(ctx).unwrap();
                    let folder = *ctx.table.seats.iter().find(|p| p.folded).unwrap();
                    let public = ctx
                        .board
                        .all_cards()
                        .into_iter()
                        .fold(0, |m, c| m | card_bit(c));
                    if alternate {
                        let other = terminal::unseen_cards(public | mask(ctx.hole));
                        ctx.hole = HoleCards::new(other[0], other[1]);
                    }
                    let deck = terminal::unseen_cards(public | mask(ctx.hole));
                    let (pools, _) = pools(
                        ctx,
                        &OpponentModel::new(&Default::default()),
                        &[folder],
                        &deck,
                        Some(&reach),
                    );
                    pools[0]
                        .iter()
                        .map(|(h, w)| (mask(*h), *w))
                        .collect::<std::collections::BTreeMap<_, _>>()
                },
            )
        };
        let at_fold = weights(&game, false);
        act(&mut game, PlayerAction::Call);
        act(&mut game, PlayerAction::Check);
        act(&mut game, PlayerAction::Check);
        assert_eq!(game.snapshot().street, Street::River);
        for alternate in [false, true] {
            let later = weights(&game, alternate);
            let common: Vec<_> = later
                .iter()
                .filter_map(|(h, w)| Some((at_fold.get(h)?, w)))
                .collect();
            assert!(common.len() > 500 && later.len() < at_fold.len());
            assert!(common.iter().all(|(a, b)| a == b));
        }
    }

    #[test]
    fn blueprint_all_in_uses_dealt_pockets_and_only_live_hands_contest() {
        for n in 2..=9 {
            let seats = (0..n)
                .map(|i| (PlayerId(i as u64 + 1), Chips(1000), i as u8))
                .collect();
            let mut game = GameHand::new_with_rng(
                seats,
                0,
                Chips(10),
                Chips(5),
                PokerRng::from_seed_bytes([27; 32]),
            );
            game.start().unwrap();
            let live = n.min(3);
            for _ in live..n {
                act(&mut game, PlayerAction::Fold);
            }
            act(&mut game, PlayerAction::Raise { amount: Chips(25) });
            for _ in 1..live {
                act(&mut game, PlayerAction::Call);
            }
            act(&mut game, PlayerAction::AllIn);
            let snap = game.snapshot();
            snapshot_with(
                &game,
                |_| {},
                |ctx| {
                    let stats = std::collections::HashMap::new();
                    let model = OpponentModel::new(&stats);
                    let reach = preflop_blueprint::flop_reach(ctx).unwrap();
                    let known = ctx
                        .board
                        .all_cards()
                        .into_iter()
                        .fold(mask(ctx.hole), |m, c| m | card_bit(c));
                    let deck = terminal::unseen_cards(known);
                    let other: Vec<_> = ctx
                        .table
                        .seats
                        .iter()
                        .copied()
                        .filter(|p| p.seat != ctx.seat)
                        .collect();
                    let (data, _) = pools(ctx, &model, &other, &deck, Some(&reach));
                    assert_eq!(data.len(), n - 1);
                    for (p, pool) in other.iter().zip(&data) {
                        assert!(!pool.is_empty());
                        assert!(pool
                            .iter()
                            .all(|(h, w)| *w > 0.0 && reach.weight(p.seat, *h).unwrap() > 0.0));
                        if p.folded {
                            assert!(pool
                                .iter()
                                .all(|(h, w)| Some(*w) == reach.weight(p.seat, *h)));
                        }
                    }
                    let mut rng = StdRng::seed_from_u64(891);
                    let hands = sample_holes(&HolePools::new(&data), &mut rng).unwrap();
                    let blocked = hands.iter().fold(known, |m, &h| m | mask(h));
                    assert_eq!(blocked.count_ones(), 3 + 2 * n as u32);
                    ctx.all_in_public = Some(AllInPublic {
                        contributions: snap
                            .players
                            .iter()
                            .map(|p| (p.seat, 1000 - p.stack.0))
                            .collect(),
                        shared_ante: None,
                        squid: None,
                        mushrooms: None,
                    });
                    let action = defend(ctx, &model).unwrap();
                    assert!(game
                        .validate_action(snap.current_actor.unwrap(), &action)
                        .is_ok());
                    let evidence = ctx.all_in_evidence.unwrap();
                    assert!(evidence.blueprint_reach);
                    assert!(evidence.squid_call_minus_fold.is_none());
                },
            );
        }
    }
}
