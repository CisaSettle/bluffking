//! Heads-up final fold/call decision under the public range model. The last
//! wager may have any engine-legal size or follow raises. With no subsequent
//! betting, every unexamined runout pays between zero and the contestable pot.
//! Stop only when even those extremes give the same optimal action.

use super::{
    all_in::{card_bit, mask},
    preflop_blueprint::{flop_reach, FlopReach},
    strategy::LineEvidence,
    terminal::unseen_cards,
    BotPersona, DecisionContext,
};
use engine::eval::{board_eval, rank_with_board};
use engine::{BoardCards, HoleCards, PlayerAction, Street};
use std::{cmp::Ordering, time::Instant};

pub(crate) struct Request {
    board: BoardCards,
    hero: HoleCards,
    opponent: u8,
    reach: FlopReach,
    line: LineEvidence,
    call: u32,
    pot: u32,
    odd: bool,
}

impl Request {
    pub(crate) fn from_context(ctx: &DecisionContext<'_>) -> Option<Self> {
        if ctx.persona != BotPersona::Shark
            || !ctx.plain_cash
            || ctx.has_straddle
            || !matches!(ctx.street, Street::Flop | Street::Turn)
            || ctx.table.seats.len() != 2
            || ctx.to_call.0 == 0
            || ctx.can_raise
        {
            return None;
        }
        let opp = ctx
            .table
            .seats
            .iter()
            .find(|p| p.seat != ctx.seat && !p.folded)?;
        let call = ctx.to_call.0.min(ctx.stack_chips);
        if call == 0 || (!opp.all_in && call != ctx.stack_chips) {
            return None;
        }
        // Any unmatched covering wager returns to the bettor on every outcome.
        let pot = ctx
            .pot
            .0
            .checked_sub(ctx.to_call.0 - call)?
            .checked_add(call)?;
        let reach = flop_reach(ctx)?;
        if reach.weight(ctx.seat, ctx.hole)? <= 0. {
            return None;
        }
        let line = match ctx.street {
            Street::Flop => LineEvidence::before_turn(ctx, opp.seat),
            Street::Turn => LineEvidence::before_river(ctx, opp.seat),
            _ => return None,
        };
        Some(Self {
            board: ctx.board.clone(),
            hero: ctx.hole,
            opponent: opp.seat,
            reach,
            line,
            call,
            pot,
            odd: ctx.seat != ctx.table.dealer_seat,
        })
    }

    pub(crate) fn solve(&self, deadline: Instant) -> Option<PlayerAction> {
        if Instant::now() >= deadline {
            return None;
        }
        let known = self
            .board
            .iter()
            .fold(mask(self.hero), |m, c| m | card_bit(c));
        if known.count_ones() as usize != self.board.count() + 2 {
            return None;
        }
        let cards = unseen_cards(known);
        let mut hands = Vec::new();
        for (i, &a) in cards.iter().enumerate() {
            for &b in &cards[i + 1..] {
                let h = HoleCards::new(a, b);
                let w = self.reach.weight(self.opponent, h)? * self.line.weight(h);
                if !w.is_finite() || w < 0. {
                    return None;
                }
                if w > 0. {
                    hands.push((h, mask(h), w));
                }
            }
        }
        let mass: f64 = hands.iter().map(|h| h.2).sum();
        if mass <= 0. {
            return None;
        }
        // Ordering changes how soon the bound closes, never which action wins.
        hands.sort_unstable_by(|a, b| b.2.total_cmp(&a.2));
        let mut runouts = Vec::new();
        let mut board = self.board.clone();
        let mut record = |board: &BoardCards, mask| {
            let be = board_eval(board);
            runouts.push((mask, be, rank_with_board(&be, &self.hero)));
        };
        let outcomes = if self.board.turn.is_some() {
            for &river in &cards {
                board.river = Some(river);
                record(&board, card_bit(river));
            }
            44
        } else {
            for (i, &turn) in cards.iter().enumerate() {
                board.turn = Some(turn);
                for &river in &cards[i + 1..] {
                    board.river = Some(river);
                    record(&board, card_bit(turn) | card_bit(river));
                }
            }
            990
        };
        let mut won = 0.;
        let mut accounted = 0.;
        let threshold = mass * f64::from(self.call);
        let slack = mass * f64::from(self.pot) * 1e-10;
        let tied = self.pot / 2 + if self.odd { self.pot % 2 } else { 0 };
        for (h, blocked, weight) in hands {
            if Instant::now() >= deadline {
                return None;
            }
            let mut award = 0u64;
            for (dealt, board, hero) in &runouts {
                if dealt & blocked == 0 {
                    award += u64::from(match hero.cmp(&rank_with_board(board, &h)) {
                        Ordering::Greater => self.pot,
                        Ordering::Equal => tied,
                        Ordering::Less => 0,
                    });
                }
            }
            won += weight * (award as f64 / f64::from(outcomes));
            accounted += weight;
            if won > threshold + slack {
                return Some(PlayerAction::Call);
            }
            if won + (mass - accounted).max(0.) * f64::from(self.pot) < threshold - slack {
                return Some(PlayerAction::Fold);
            }
        }
        Some(if won >= threshold {
            PlayerAction::Call
        } else {
            PlayerAction::Fold
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::{
        postflop_work::{Hand, Pending, Policy},
        preflop_blueprint::snapshot_with,
        table_decision_with_postflop,
    };
    use engine::{Chips, GameHand, PlayerId, PokerRng};
    // Independent, unpruned sum grouped by *public runout*. This checks both
    // the early-stop inequalities and the denominator after private blockers.
    fn exhaustive(req: &Request) -> PlayerAction {
        let visible = req
            .board
            .all_cards()
            .into_iter()
            .fold(mask(req.hero), |m, c| m | card_bit(c));
        let deck = unseen_cards(visible);
        let hands: Vec<_> = deck
            .iter()
            .enumerate()
            .flat_map(|(i, &a)| deck[i + 1..].iter().map(move |&b| HoleCards::new(a, b)))
            .map(|hole| {
                (
                    hole,
                    mask(hole),
                    req.reach.weight(req.opponent, hole).unwrap() * req.line.weight(hole),
                )
            })
            .filter(|h| h.2 > 0.)
            .collect();
        let mut ev = 0.;
        let mut visit = |board: &BoardCards, dealt: u64| {
            let board = board_eval(board);
            let rank = rank_with_board(&board, &req.hero);
            for &(hole, blocked, weight) in &hands {
                if dealt & blocked != 0 {
                    continue;
                }
                let cash = match rank.cmp(&rank_with_board(&board, &hole)) {
                    Ordering::Greater => req.pot,
                    Ordering::Equal => req.pot / 2 + if req.odd { req.pot % 2 } else { 0 },
                    Ordering::Less => 0,
                };
                ev += weight * (f64::from(cash) - f64::from(req.call));
            }
        };
        for (i, &river) in deck.iter().enumerate() {
            let mut board = req.board.clone();
            board.river = Some(river);
            if board.turn.is_some() {
                visit(&board, card_bit(river));
            } else {
                for &turn in &deck[i + 1..] {
                    board.turn = Some(turn);
                    visit(&board, card_bit(turn) | card_bit(river));
                }
            }
        }
        if ev >= 0. {
            PlayerAction::Call
        } else {
            PlayerAction::Fold
        }
    }

    #[tokio::test]
    async fn terminal_range_prices_flop_and_turn_closing_raises_through_real_worker() {
        let _guard = crate::bot::postflop_work::TEST_WORKER.lock().await;
        for street in [Street::Flop, Street::Turn] {
            let hand = (1..=128)
                .find_map(|seed| {
                    let mut h = GameHand::new_with_rng(
                        vec![(PlayerId(1), Chips(1000), 3), (PlayerId(2), Chips(1375), 6)],
                        0,
                        Chips(10),
                        Chips(5),
                        PokerRng::from_seed_bytes([seed; 32]),
                    );
                    h.start().unwrap();
                    let mut act = |a| {
                        h.apply_action(h.snapshot().current_actor.unwrap(), a)
                            .unwrap();
                    };
                    act(PlayerAction::Raise { amount: Chips(25) });
                    act(PlayerAction::Call);
                    if street == Street::Turn {
                        act(PlayerAction::Check);
                        act(PlayerAction::Check);
                    }
                    act(PlayerAction::Check);
                    act(PlayerAction::Raise { amount: Chips(17) });
                    act(PlayerAction::AllIn);
                    snapshot_with(
                        &h,
                        |_| {},
                        |ctx| {
                            Request::from_context(ctx).is_some()
                                && crate::bot::terminal::decision(ctx).is_none()
                        },
                    )
                    .then_some(h)
                })
                .unwrap();
            let pending =
                snapshot_with(&hand, |_| {}, |ctx| Hand::default().prepare(ctx, None)).unwrap();
            let Pending::TerminalRange(rx) = pending else {
                panic!("expected HU terminal range worker")
            };
            let decision = rx.await.unwrap().expect("certified terminal response");
            let (action, _, source) = snapshot_with(
                &hand,
                |_| {},
                |ctx| {
                    let r = Request::from_context(ctx).unwrap();
                    assert_eq!((r.call, r.pot), (958, 2000));
                    assert_eq!(decision, exhaustive(&r));
                    table_decision_with_postflop(
                        ctx,
                        None,
                        Some(Policy::TerminalRange(decision.clone())),
                    )
                },
            );
            assert_eq!(source, "hu_terminal_range_ev");
            assert!(matches!(action, PlayerAction::Call | PlayerAction::Fold));
            assert!(hand
                .validate_action(hand.snapshot().current_actor.unwrap(), &action)
                .is_ok());
        }
    }
}
