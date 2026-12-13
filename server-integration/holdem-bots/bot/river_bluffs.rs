//! What a player's called river wagers turn out to be.
//!
//! The range model narrows a bettor's range on every wager, larger wagers
//! more, and the online line pressure can at most undo that narrowing back
//! to the range that reached the river. A player who overbets the river
//! mostly with air (prod 2026-12-06…10, six-seat 10/20 gold-bean Shark
//! tables: 31 heads-up river overbets averaging 368 bb, 87% of them weaker
//! than half of all holdings, 68% folded to) holds a range weaker than that,
//! and the bots kept folding second pairs and weak top pairs for ~7,400 bb.
//!
//! Keep called, publicly tabled wagers per player and size class. A read
//! can raise the equity estimate only when the bluffs alone return more
//! than the model already predicts. Assigning the modelled equity again to
//! every non-bluff would count its existing bluffs twice. Extra calls fade
//! as value showdowns replace bluffs in the player's window.
//!
//! Inputs are public: the tabled cards of past showdowns, this hand's public
//! actions and the bot's own cards.

use super::*;

/// Shrink the return from observed bluffs toward the model for this spot.
const PRIOR_WEIGHT: f64 = 6.0;
/// Fewer tabled wagers than this of the size faced leave the model unchanged.
const MIN_SHOWDOWNS: u8 = 2;

/// The read of one showdown: `seat` made the river's last wager increase of
/// `size` class and tabled a bluff (`true`) or not.
pub struct Tabled {
    pub seat: u8,
    size: Size,
    bluff: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Size {
    Bet(usize),
    Shove(usize),
}

// A cheap all-in is neither a deep shove nor an ordinary overbet.
// Use the public increase for the bettor's showdown range. The calling
// seat's effective price separately determines the result read in adapt.
fn size(action: &PlayerAction, amount: u32, pot: u32, call: u32, blinds: (u32, u32)) -> Size {
    if matches!(action, PlayerAction::AllIn) {
        Size::Shove(crate::bot_adapt::river_shove_size(
            u64::from(amount.saturating_sub(call)),
            u64::from(pot) + u64::from(call),
        ) as usize)
    } else {
        Size::Bet(opening_read::size_class(
            Street::River,
            action,
            amount,
            pot,
            call,
            blinds,
        ))
    }
}

/// The showdown of `result` that informs the read of the river's last
/// aggressor, when that wager was called and its cards were tabled.
pub fn tabled(
    river: &[engine::StreetActionFact],
    result: &engine::game::HandResult,
    seat_of: impl Fn(engine::PlayerId) -> Option<u8>,
    tabled_seats: &std::collections::HashSet<u8>,
    blinds: (u32, u32),
) -> Option<Tabled> {
    let index = river.iter().rposition(|f| f.increased_bet)?;
    // A short stack already all-in can force a showdown even if every
    // remaining opponent folds to this side-pot wager.
    if !river[index + 1..].iter().any(|f| f.is_call_like()) {
        return None;
    }
    let fact = &river[index];
    let seat = seat_of(fact.player_id)?;
    if !tabled_seats.contains(&seat) || result.board.count() != 5 {
        return None;
    }
    let entry = result
        .showdown
        .iter()
        .find(|e| e.player_id == fact.player_id)?;
    Some(Tabled {
        seat,
        size: size(
            &history::postflop_action(fact),
            fact.amount.0,
            fact.pot_before.0,
            fact.to_call_before.0,
            blinds,
        ),
        bluff: adapt::tabled_bluff(entry.hole_cards, &result.board),
    })
}

/// Record one tabled river wager in a hand's observations.
pub fn observe(stats: &mut OpponentStats, shown: &Tabled) {
    let read = match shown.size {
        Size::Bet(i) => &mut stats
            .river_wager_bluffs
            .get_or_insert_with(Default::default)[i],
        Size::Shove(i) => &mut stats
            .river_shove_bluffs
            .get_or_insert_with(Default::default)[i],
    };
    read.observe(shown.bluff);
}

/// Bluffs and showdowns in this player's matching river wager window.
fn facing_counts(ctx: &DecisionContext<'_>, seat: u8) -> Option<(f64, f64)> {
    if ctx.street != Street::River || ctx.board.count() != 5 {
        return None;
    }
    let wager = ctx
        .squid_defense
        .history
        .as_deref()?
        .iter()
        .rev()
        .find(|a| a.street == Street::River && a.increased_bet)?;
    if wager.seat != seat {
        return None;
    }
    let size = size(
        &wager.action,
        wager.amount,
        wager.pot_before,
        wager.to_call_before,
        (ctx.squid_defense.small_blind, ctx.big_blind),
    );
    let read = ctx.squid_defense.reads.iter().find(|r| r.seat == seat)?;
    let sample = match size {
        Size::Bet(i) => read.river_bluffs?[i],
        Size::Shove(i) => read.river_shove_bluffs?[i],
    };
    let n = sample.opportunities.min(32);
    if n < MIN_SHOWDOWNS {
        return None;
    }
    let mask = u32::MAX >> (32 - n);
    let bluffs = (sample.recent & mask).count_ones();
    Some((f64::from(bluffs), f64::from(n)))
}

/// Share of the pot `ctx.hole` wins against hands weaker than half of all
/// holdings on this board (cards the bot holds excluded).
fn share_against_bluffs(ctx: &DecisionContext<'_>) -> Option<f64> {
    // `adapt::tabled_bluff` compares each candidate with the 990 hands
    // excluding that candidate's two cards. Hero's blockers only determine
    // which candidates are possible. Rank all 1,081 board-legal hands once.
    let known = ctx.board.iter().fold(0, |m, c| m | all_in::card_bit(c));
    let deck = terminal::unseen_cards(known);
    let eval = engine::eval::board_eval(ctx.board);
    let hero = engine::eval::rank_with_board(&eval, &ctx.hole);
    let mut ranks = Vec::with_capacity(deck.len() * (deck.len() - 1) / 2);
    for (i, &a) in deck.iter().enumerate() {
        for (j, &b) in deck.iter().enumerate().skip(i + 1) {
            let rank = engine::eval::rank_with_board(&eval, &HoleCards::new(a, b));
            ranks.push((rank, i as u8, j as u8));
        }
    }
    ranks.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
    let pairs = (deck.len() - 2) * (deck.len() - 3) / 2;
    let half = pairs.div_ceil(2);
    let blocked = all_in::mask(ctx.hole);
    let mut stronger = 0;
    let mut by_card = [0usize; 52];
    let (mut bluffs, mut won) = (0.0, 0.0);
    for tied in ranks.chunk_by(|a, b| a.0 == b.0) {
        for &(rank, i, j) in tied {
            let (i, j) = (usize::from(i), usize::from(j));
            // No stronger holding can contain both candidate cards. Add
            // ties only after pricing this rank, so neither count includes them.
            let better = stronger - by_card[i] - by_card[j];
            if better < half
                || (all_in::card_bit(deck[i]) | all_in::card_bit(deck[j])) & blocked != 0
            {
                continue;
            }
            bluffs += 1.0;
            won += match hero.cmp(&rank) {
                std::cmp::Ordering::Greater => 1.0,
                std::cmp::Ordering::Equal => 0.5,
                std::cmp::Ordering::Less => 0.0,
            };
        }
        stronger += tied.len();
        for &(_, i, j) in tied {
            by_card[usize::from(i)] += 1;
            by_card[usize::from(j)] += 1;
        }
    }
    (bluffs > 0.0).then(|| won / bluffs)
}

/// Leave the model unchanged unless the returns from the observed bluff
/// frequency alone exceed it. Smooth only that excess, so an unread player
/// or one who only showed value never contributes synthetic bluffs.
pub(super) fn share(ctx: &DecisionContext<'_>, seat: u8, modelled: f64) -> f64 {
    let Some((bluffs, n)) = facing_counts(ctx, seat) else {
        return modelled;
    };
    let expected = modelled * n;
    if bluffs <= expected {
        return modelled;
    }
    let Some(against_bluffs) = share_against_bluffs(ctx) else {
        return modelled;
    };
    modelled + (bluffs * against_bluffs - expected).max(0.0) / (n + PRIOR_WEIGHT)
}

/// Whether calling the river wager faced heads-up pays on its read's bluffs
/// alone (the value part counted as lost): the check for an all-in priced
/// without the read. `false` without a read of this size.
pub(super) fn bluffs_pay(ctx: &DecisionContext<'_>) -> bool {
    if ctx.street != Street::River
        || ctx.to_call.0 == 0
        || ctx.table.live_opponents(ctx.seat) != Some(1)
    {
        return false;
    }
    let Some(seat) = ctx
        .table
        .seats
        .iter()
        .find(|s| s.seat != ctx.seat && !s.folded)
        .map(|s| s.seat)
    else {
        return false;
    };
    let equity = share(ctx, seat, 0.0);
    let call = ctx.to_call.0.min(ctx.stack_chips);
    let pot = ctx.pot.0.saturating_sub(ctx.to_call.0 - call);
    equity * (f64::from(pot) + f64::from(call)) > f64::from(call)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::shark::tests::opening;
    use engine::card::parse_card;
    use engine::{GameHand, PlayerId, PokerRng};
    use rand::SeedableRng;
    use std::collections::HashMap;

    fn board(names: [&str; 5]) -> BoardCards {
        let [a, b, c, d, e] = names.map(|s| parse_card(s).unwrap());
        BoardCards {
            flop: Some([a, b, c]),
            turn: Some(d),
            river: Some(e),
        }
    }

    #[test]
    fn bluff_pricing_uses_the_same_blockers_as_each_tabled_hand() {
        let mut rng = StdRng::seed_from_u64(1);
        for cards in [
            ["2c", "3s", "8h", "7s", "9s"],
            ["Ah", "Ad", "5s", "5d", "2h"],
            ["Ts", "9s", "7s", "3s", "Js"],
            ["Ts", "Js", "Qs", "Ks", "As"],
        ] {
            let board = board(cards);
            let mut ctx = opening(&mut rng, &board, &[]);
            ctx.hole = HoleCards::new(parse_card("Qd").unwrap(), parse_card("Jh").unwrap());
            let hero = engine::rank_hand(&ctx.hole, &board);
            let known = board
                .iter()
                .fold(all_in::mask(ctx.hole), |m, c| m | all_in::card_bit(c));
            let deck = terminal::unseen_cards(known);
            let (mut count, mut won) = (0., 0.);
            for (i, &a) in deck.iter().enumerate() {
                for &b in &deck[i + 1..] {
                    let hand = HoleCards::new(a, b);
                    if adapt::tabled_bluff(hand, &board) {
                        count += 1.;
                        let other = engine::rank_hand(&hand, &board);
                        won += if hero > other {
                            1.
                        } else if hero == other {
                            0.5
                        } else {
                            0.
                        };
                    }
                }
            }
            assert_eq!(
                share_against_bluffs(&ctx),
                (count > 0.).then(|| won / count),
                "{cards:?}"
            );
        }
    }

    #[test]
    fn river_bluffs_require_evidence_from_the_same_player_and_size() {
        let board = board(["As", "Kd", "8c", "5h", "2c"]);
        let seats = [
            SeatPublic {
                seat: 0,
                stack: 200,
                ..Default::default()
            },
            SeatPublic {
                seat: 1,
                stack: 0,
                all_in: true,
                committed_this_street: 200,
                ..Default::default()
            },
        ];
        let stats = HashMap::new();
        let model = OpponentModel::new(&stats);
        let decision = |seat, size, n, bluffs| {
            let mut rng = StdRng::seed_from_u64(1);
            let mut ctx = opening(&mut rng, &board, &seats);
            ctx.hole = HoleCards::new(parse_card("8d").unwrap(), parse_card("6c").unwrap());
            ctx.can_raise = false;
            ctx.to_call = Chips(200);
            ctx.pot = Chips(300);
            ctx.current_bet = Chips(200);
            ctx.last_aggressor_seat = Some(1);
            ctx.all_in_public = Some(AllInPublic {
                contributions: vec![(0, 50), (1, 250)],
                shared_ante: None,
                squid: None,
                mushrooms: None,
            });
            let history = [PublicAction {
                street: Street::River,
                seat: 1,
                action: PlayerAction::AllIn,
                increased_bet: true,
                full_raise: true,
                amount: 200,
                committed_to: 200,
                to_call_before: 0,
                pot_before: 100,
            }];
            ctx.public_history = Some(&history);
            ctx.squid_defense.history = Some(history.to_vec());
            let mut stats = OpponentStats::default();
            for i in 0..n {
                observe(
                    &mut stats,
                    &Tabled {
                        seat,
                        size,
                        bluff: i < bluffs,
                    },
                );
            }
            ctx.squid_defense.reads = vec![SquidRead::observed(seat, &stats)];
            let equity = share(&ctx, 1, 0.30);
            let action = table_decision(&mut ctx, Some(&model)).0;
            assert!(ctx.all_in_evidence.unwrap().call_minus_fold < 0.);
            (equity, action)
        };
        let neutral = (0.30, PlayerAction::Fold);
        for (seat, size, n, bluffs) in [
            (1, Size::Shove(2), 2, 0),
            (1, Size::Shove(2), 1, 1),
            (0, Size::Shove(2), 12, 12),
            (1, Size::Bet(2), 12, 12),
            (1, Size::Shove(0), 12, 12),
            (1, Size::Shove(3), 12, 12),
            (1, Size::Shove(2), 10, 3),
        ] {
            assert_eq!(decision(seat, size, n, bluffs), neutral);
        }
        // Two shown bluffs cannot by themselves justify a 2x-pot call.
        assert_eq!(decision(1, Size::Shove(2), 2, 2).1, PlayerAction::Fold);
        assert_eq!(decision(1, Size::Shove(2), 12, 12).1, PlayerAction::Call);
        assert_eq!(decision(1, Size::Shove(2), 44, 12), neutral);
    }

    #[test]
    fn a_raise_to_stack_and_an_explicit_shove_share_only_the_same_shove_window() {
        let fact = engine::StreetActionFact {
            player_id: PlayerId(1),
            action: PlayerAction::Raise { amount: Chips(50) },
            amount: Chips(50),
            committed_to: Chips(50),
            stack_before: Chips(50),
            stack_after: Chips::ZERO,
            to_call_before: Chips::ZERO,
            pot_before: Chips(100),
            increased_bet: true,
            full_raise: true,
        };
        let history = public_action_history([(Street::River, vec![fact])], |_| Some(1)).unwrap();
        let wager = &history[0];
        assert_eq!(wager.action, PlayerAction::AllIn);
        let class = size(&wager.action, wager.amount, wager.pot_before, 0, (5, 10));
        assert_eq!(class, Size::Shove(0));
        let mut first = OpponentStats::default();
        let mut last = OpponentStats::default();
        observe(
            &mut first,
            &Tabled {
                seat: 1,
                size: class,
                bluff: true,
            },
        );
        observe(
            &mut last,
            &Tabled {
                seat: 1,
                size: Size::Shove(0),
                bluff: false,
            },
        );
        let combined = last.after(&first);
        let saved = serde_json::to_vec(&combined).unwrap();
        let stored: OpponentStats = serde_json::from_slice(&saved).unwrap();
        assert_eq!(
            stored.river_shove_bluffs.unwrap()[0],
            ShoveRead {
                opportunities: 2,
                recent: 2
            }
        );
        assert!(stored.river_wager_bluffs.is_none());
    }

    #[test]
    fn only_called_tabled_bets_train_the_matching_rounded_size() {
        let mut game = GameHand::new_with_rng(
            vec![
                (PlayerId(1), Chips(200), 0),
                (PlayerId(2), Chips(200), 1),
                (PlayerId(3), Chips(10), 2),
            ],
            0,
            Chips(10),
            Chips(5),
            PokerRng::from_seed_bytes([9; 32]),
        );
        game.start().unwrap();
        for action in [
            PlayerAction::Call,
            PlayerAction::Call,
            PlayerAction::Raise { amount: Chips(13) },
            PlayerAction::Call,
            PlayerAction::Check,
            PlayerAction::Check,
            // 56 in the pot. A half pot rounds to 30 on this table.
            PlayerAction::Raise { amount: Chips(30) },
        ] {
            game.apply_action(game.current_actor().unwrap(), action)
                .unwrap();
        }
        let seat = |p: PlayerId| Some((p.0 - 1) as u8);
        let settle = |mut hand: GameHand, action| {
            hand.apply_action(hand.current_actor().unwrap(), action)
                .unwrap();
            let result = hand.finish();
            let river = hand.street_action_facts(Street::River);
            assert!(result.showdown.len() >= 2);
            assert!(tabled(&river, &result, seat, &Default::default(), (5, 10)).is_none());
            tabled(&river, &result, seat, &[1].into(), (5, 10))
        };
        assert!(settle(game.clone(), PlayerAction::Fold).is_none());
        let shown = settle(game.clone(), PlayerAction::Call).unwrap();
        assert_eq!((shown.seat, shown.size), (1, Size::Bet(0)));
        preflop_blueprint::snapshot_with(
            &game,
            |_| {},
            |ctx| {
                ctx.squid_defense.small_blind = 5;
                ctx.squid_defense.history = ctx.public_history.map(<[_]>::to_vec);
                let mut stats = OpponentStats::default();
                observe(&mut stats, &shown);
                observe(
                    &mut stats,
                    &Tabled {
                        bluff: !shown.bluff,
                        ..shown
                    },
                );
                ctx.squid_defense.reads = vec![SquidRead::observed(shown.seat, &stats)];
                assert_eq!(facing_counts(ctx, shown.seat), Some((1., 2.)));
            },
        );
    }
}
