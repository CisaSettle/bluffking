//! Preflop play for the mushroom pool ([`MushroomPublic`]): the small blind
//! takes every planted chip by winning the main pot alone, so it is a side
//! prize far larger than the blinds. Uses only public data and own cards.
use super::all_in::{card_bit, mask, payouts};
use super::*;
use engine::{Card, Suit};
use rand::{seq::SliceRandom, SeedableRng};

const TRIALS: u32 = 512;

fn planted<'a>(ctx: &'a DecisionContext<'_>) -> Option<&'a MushroomPublic> {
    let m = ctx.all_in_public.as_ref()?.mushrooms.as_ref()?;
    ctx.table.seat_entry(m.small_blind).filter(|s| !s.folded)?;
    Some(m)
}

/// The raiser to answer as if already all-in: one whose wager commits it to its
/// stack, or the only live opponent while the prize still pays for the stacks.
pub(super) fn committed_bettor(ctx: &DecisionContext<'_>) -> Option<u8> {
    // Calling a river bet already reaches showdown heads-up. Pricing an
    // imaginary shove against a fold cannot establish that raising is
    // better than calling at the offered price.
    if ctx.street == Street::River {
        return None;
    }
    let m = planted(ctx)?;
    let bettor = ctx.last_aggressor_seat.filter(|s| *s != ctx.seat)?;
    let s = ctx
        .table
        .seats
        .iter()
        .find(|s| s.seat == bettor && !s.folded)?;
    let hero = ctx.committed_this_street.0.saturating_add(ctx.stack_chips);
    let total = s.committed_this_street.saturating_add(s.stack).min(hero);
    let prize = m.value(ctx.seat, Some(m.small_blind)).abs();
    let alone = ctx.table.live_opponents(ctx.seat) == Some(1)
        && f64::from(total) <= 4.0 * prize + f64::from(ctx.pot.0);
    (alone || s.committed_this_street.saturating_mul(3) >= total).then_some(bettor)
}

/// Least width of `seat`'s betting range: the share of hands for which taking
/// the pot and the mushrooms uncontested repays the chips risked. Every
/// further live opponent makes that less likely.
pub(super) fn raise_width(ctx: &DecisionContext<'_>, seat: u8) -> f64 {
    let Some(m) = planted(ctx) else {
        return 0.0;
    };
    let Some(wager) = ctx.table.seats.iter().find(|s| s.seat == seat) else {
        return 0.0;
    };
    let prize = m.value(seat, Some(m.small_blind)).abs();
    // Reconstruct the field when the wager was made. A later fold
    // cannot turn a shove into four opponents into a heads-up steal,
    // and subsequent calls cannot become dead money for that wager.
    let history = ctx.public_history.unwrap_or_default();
    let raised = history
        .iter()
        .rposition(|a| a.street == ctx.street && a.seat == seat && a.increased_bet);
    let mut cap = 0;
    let mut opponents = 0;
    for other in ctx.table.seats.iter().filter(|s| s.seat != seat) {
        if !other.folded
            || raised.is_some_and(|i| {
                history[i + 1..]
                    .iter()
                    .any(|a| a.seat == other.seat && matches!(a.action, PlayerAction::Fold))
            })
        {
            cap = cap.max(other.committed_this_street.saturating_add(other.stack));
            opponents += 1;
        }
    }
    let (before, risk) = if let Some(i) = raised {
        let action = &history[i];
        let invested = action.committed_to.saturating_sub(action.amount);
        (
            action.pot_before,
            action.committed_to.min(cap).saturating_sub(invested),
        )
    } else {
        (
            ctx.pot.0.saturating_sub(wager.committed_this_street),
            wager.committed_this_street.min(cap),
        )
    };
    let dead = prize + f64::from(before);
    if dead == 0.0 {
        return 0.0;
    }
    let risk = f64::from(risk);
    (dead / (dead + risk))
        .powf(opponents.max(1) as f64 - 0.65)
        .min(0.85)
}

/// The small blind moves in when the prize repays it even against opponents
/// who call tight and opponents who call loose.
pub(super) fn shove(ctx: &DecisionContext<'_>) -> Option<PlayerAction> {
    let m = planted(ctx)?;
    if ctx.street != Street::Preflop
        || ctx.seat != m.small_blind
        || !ctx.can_raise
        || !ctx.table.is_known()
        || ctx
            .table
            .seats
            .iter()
            .any(|s| s.seat != ctx.seat && !s.folded && s.all_in)
    {
        return None;
    }
    let prize = m.value(ctx.seat, Some(ctx.seat));
    let opponents: Vec<&SeatPublic> = ctx
        .table
        .seats
        .iter()
        .filter(|s| s.seat != ctx.seat && !s.folded)
        .collect();
    let hero = ctx.committed_this_street.0.saturating_add(ctx.stack_chips);
    let risk = opponents
        .iter()
        .map(|s| s.stack.saturating_add(s.committed_this_street).min(hero))
        .max()?
        .saturating_sub(ctx.committed_this_street.0);
    // Deep stacks keep the ordinary strategy: the prize no longer pays a shove.
    if risk <= ctx.to_call.0 || prize <= 0.0 || f64::from(risk) > 4.0 * prize {
        return None;
    }
    let public = ctx.all_in_public.as_ref()?;
    if public
        .contributions
        .iter()
        .map(|&(_, n)| u64::from(n))
        .sum::<u64>()
        != u64::from(ctx.pot.0)
    {
        return None;
    }
    let pots = ShovePot::new(public, ctx.table.seat_entry(ctx.seat)?, &opponents, risk)?;
    // The loose width of each opponent follows how that player has answered
    // the bots' preflop all-ins ([`adapt::RaiseRead::shove_fold`]): one who
    // calls them more often than the assumed width is priced as calling that
    // often.
    let fold = adapt::shove_fold_prior(opponents.len());
    let loose: Vec<f64> = opponents
        .iter()
        .map(|s| {
            let read = ctx
                .squid_defense
                .reads
                .iter()
                .find(|r| r.seat == s.seat)
                .map_or(0.0, |r| r.raise.shove_fold);
            1.0 - adapt::read_share(fold, read)
        })
        .collect();
    let tight = vec![0.15; opponents.len()];
    let shown: Vec<Option<Entered>> = opponents.iter().map(|s| entered(ctx, s.seat)).collect();
    let value = [tight, loose]
        .iter()
        .map(|widths| shove_value(ctx, &pots, &shown, widths, prize))
        .fold(f64::INFINITY, f64::min);
    (value > f64::from(ctx.big_blind)).then_some(PlayerAction::AllIn)
}

/// What a live opponent's own raise, or call of a re-raise, this street says
/// about the hand it holds when the shove reaches it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Entered {
    /// Share of all hands it entered with.
    range: f64,
    /// Share of all hands it continues with whatever the shove's price.
    keeps: f64,
}

/// A seat that raised holds its raising range and has chips in the pot it is
/// now priced to defend against a shove whose prize makes it any two cards:
/// an opener keeps [`OPENER_KEEPS`] of that range, a re-raiser all of it, and
/// so does a seat that called a re-raise. Callers of a single raise, limpers
/// and seats yet to act stay any two cards answering at the tested width.
///
/// Prod 2026-12-06..11, one player's six-seat tables, 306 such shoves:
/// facing it, a seat that had opened called 123 times in 196 (bots 65%, the
/// player 52%), one that had re-raised 84 in 97, one that had called a
/// re-raise 11 in 19; callers of one raise 22 in 95, limpers and seats yet to
/// act 51 in 663. Shoves with hands of the weaker half over a re-raise were
/// called 88 times in 89 and lost 36 bb each (3,200 bb); into unraised pots,
/// where half were called, they won. Every opponent used to be dealt any two
/// cards and to call with the top 15% of them.
///
/// The raise faced now is read with its player's line pressure: a line that
/// keeps taking pots uncontested is wider than the charts and folds the
/// excess, one that keeps being paid is narrower.
fn entered(ctx: &DecisionContext<'_>, seat: u8) -> Option<Entered> {
    let mut raises = 0usize;
    let mut last = None;
    for (actor, action) in ctx.street_actions {
        let raise = matches!(action, PlayerAction::Raise { .. } | PlayerAction::AllIn);
        if *actor == seat {
            if raise {
                last = Some((true, raises + 1));
            } else if matches!(action, PlayerAction::Call) {
                last = (raises > 0).then_some((false, raises));
            }
        }
        raises += usize::from(raise);
    }
    let (raised, depth) = last?;
    if depth < 2 && !raised {
        return None;
    }
    let authored = super::preflop::raiser_width(ctx, depth);
    let keeps = if depth < 2 {
        OPENER_KEEPS * authored
    } else {
        authored
    };
    let range = if raised && ctx.last_aggressor_seat == Some(seat) && ctx.line_pressure.is_finite()
    {
        adapt::range_width(authored, ctx.line_pressure)
    } else {
        authored
    };
    Some(Entered { range, keeps })
}

/// Share of its opening range an opener continues with against the shove.
const OPENER_KEEPS: f64 = 2.0 / 3.0;

/// Reshuffles of the undealt cards before a narrowed seat takes any two.
const RANGE_DEALS: usize = 8;

/// Contributions include folded chips and the bets already in the pot.
/// Only each caller's remaining price is new money. The deepest opponent
/// can fold, leaving some of the shove uncalled.
struct ShovePot {
    paid: Vec<u32>,
    hero: usize,
    risk: u32,
    ante: u32,
    /// Contribution index and chips to add, in opponent sampling order.
    calls: Vec<(usize, u32)>,
}

impl ShovePot {
    fn new(
        public: &AllInPublic,
        actor: &SeatPublic,
        opponents: &[&SeatPublic],
        risk: u32,
    ) -> Option<Self> {
        let index = |seat| public.contributions.iter().position(|&(s, _)| s == seat);
        let mut paid: Vec<_> = public.contributions.iter().map(|&(_, n)| n).collect();
        let ante = if let Some((payer, amount)) = public.shared_ante {
            let i = index(payer)?;
            paid[i] = paid[i].checked_sub(amount)?;
            amount
        } else {
            0
        };
        let hero = index(actor.seat)?;
        paid[hero] = paid[hero].checked_add(risk)?;
        let target = actor.committed_this_street.checked_add(risk)?;
        let mut calls = Vec::with_capacity(opponents.len());
        for s in opponents {
            let i = index(s.seat)?;
            let cost = target.saturating_sub(s.committed_this_street).min(s.stack);
            calls.push((i, cost));
        }
        Some(Self {
            paid,
            hero,
            risk,
            ante,
            calls,
        })
    }

    fn value(
        &self,
        own: HandRank,
        callers: impl IntoIterator<Item = (usize, HandRank)>,
        prize: f64,
    ) -> f64 {
        let mut paid = self.paid.clone();
        let mut ranks = vec![None; paid.len()];
        ranks[self.hero] = Some(own);
        for (opponent, rank) in callers {
            let (seat, cost) = self.calls[opponent];
            paid[seat] += cost;
            ranks[seat] = Some(rank);
        }
        let (won, main) = payouts(&paid, &ranks, self.ante);
        won[self.hero] - f64::from(self.risk) + if main == Some(self.hero) { prize } else { 0.0 }
    }
}

/// Mean chips a shove wins over folding when each opponent calls with the top
/// share of hands `widths` gives it.
fn shove_value(
    ctx: &DecisionContext<'_>,
    pots: &ShovePot,
    shown: &[Option<Entered>],
    widths: &[f64],
    prize: f64,
) -> f64 {
    let order = rfi_priority_order(OpenBucket::Button);
    let known = mask(ctx.hole);
    let mut deck: Vec<Card> = Rank::ALL
        .iter()
        .flat_map(|&r| Suit::ALL.iter().map(move |&s| Card::new(r, s)))
        .filter(|c| known & card_bit(*c) == 0)
        .collect();
    let mut rng = StdRng::seed_from_u64(0x4d55_5348_524f_4f4d);
    let pot = f64::from(ctx.pot.0);
    let mut sum = 0.0;
    let class = |h: &HoleCards| {
        let (a, b) = (h.card1.rank, h.card2.rank);
        (a.max(b), a.min(b), h.card1.suit == h.card2.suit)
    };
    for _ in 0..TRIALS {
        deck.shuffle(&mut rng);
        // Seats whose action narrowed their hand draw first, each from the
        // cards still undealt, until the draw lies in its range.
        let mut next = 5;
        let mut hands: Vec<Option<HoleCards>> = vec![None; shown.len()];
        for (i, entered) in shown.iter().enumerate() {
            let Some(entered) = entered else {
                continue;
            };
            let mut at = None;
            for _ in 0..RANGE_DEALS {
                at = (next..deck.len() - 1).step_by(2).find(|&k| {
                    let h = HoleCards::new(deck[k], deck[k + 1]);
                    let mix = class_mix_in_order(order, class(&h), entered.range * 100.0);
                    rng.gen_bool(mix.clamp(0.0, 1.0))
                });
                if at.is_some() {
                    break;
                }
                deck[next..].shuffle(&mut rng);
            }
            let k = at.unwrap_or(next);
            deck.swap(next, k);
            deck.swap(next + 1, k + 1);
            hands[i] = Some(HoleCards::new(deck[next], deck[next + 1]));
            next += 2;
        }
        let callers: Vec<_> = hands
            .into_iter()
            .zip(shown)
            .zip(widths)
            .map(|((hand, entered), width)| {
                let width = width.clamp(0.0, 1.0);
                let hand = hand.unwrap_or_else(|| {
                    next += 2;
                    HoleCards::new(deck[next - 2], deck[next - 1])
                });
                (hand, entered.map_or(width, |e| width.max(e.keeps)))
            })
            .enumerate()
            .filter(|(_, (h, keeps))| {
                rng.gen_bool(class_mix_in_order(order, class(h), keeps * 100.0).clamp(0.0, 1.0))
            })
            .map(|(i, (h, _))| (i, h))
            .collect();
        if callers.is_empty() {
            sum += pot + prize;
            continue;
        }
        let board = engine::eval::board_eval(&BoardCards {
            flop: Some([deck[0], deck[1], deck[2]]),
            turn: Some(deck[3]),
            river: Some(deck[4]),
        });
        let own = engine::eval::rank_with_board(&board, &ctx.hole);
        let ranks = callers
            .into_iter()
            .map(|(i, h)| (i, engine::eval::rank_with_board(&board, &h)));
        sum += pots.value(own, ranks, prize);
    }
    sum / f64::from(TRIALS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(seat: u8, committed_this_street: u32, stack: u32) -> SeatPublic {
        SeatPublic {
            seat,
            stack,
            committed_this_street,
            ..Default::default()
        }
    }

    #[test]
    fn mushroom_shove_counts_a_raisers_bet_once() {
        // SB 50, raise to 3000, folded BB 100. Each live seat can play
        // 10000 total. The call adds 7000, not another 9950.
        let public = AllInPublic {
            contributions: vec![(2, 100), (0, 50), (1, 3000)],
            shared_ante: None,
            squid: None,
            mushrooms: None,
        };
        let pot =
            ShovePot::new(&public, &seat(0, 50, 9950), &[&seat(1, 3000, 17000)], 9950).unwrap();
        let own = HandRank::OnePair(1);
        let value = |rank| pot.value(own, [(0, rank)], 4000.0);
        assert_eq!(value(HandRank::HighCard(1)), 3150.0 + 7000.0 + 4000.0);
        assert_eq!(value(own), 100.0);
        assert_eq!(value(HandRank::TwoPair(1)), -9950.0);
    }

    #[test]
    fn mushroom_shove_refunds_uncalled_chips_and_splits_each_pot() {
        let public = AllInPublic {
            contributions: vec![(1, 30), (0, 5), (2, 60)],
            shared_ante: Some((2, 30)),
            squid: None,
            mushrooms: None,
        };
        let pot = ShovePot::new(
            &public,
            &seat(0, 5, 995),
            &[&seat(1, 30, 970), &seat(2, 30, 70)],
            995,
        )
        .unwrap();
        let own = HandRank::OnePair(1);
        let low = HandRank::HighCard(1);
        let high = HandRank::TwoPair(1);
        // Only the short stack calls. 900 chips come back even on a loss.
        assert_eq!(pot.value(own, [(1, high)], 400.0), -95.0);
        // Both call. Main pot 330 including the ante, side pot 1800.
        // Only a sole main-pot win earns the extra 400.
        let value = |deep, short| pot.value(own, [(0, deep), (1, short)], 400.0);
        assert_eq!(value(low, high), 1800.0 - 995.0);
        assert_eq!(value(low, own), 1800.0 + 165.0 - 995.0);
        assert_eq!(value(own, own), 900.0 + 110.0 - 995.0);
        assert_eq!(value(low, low), 1800.0 + 330.0 - 995.0 + 400.0);
    }
}
