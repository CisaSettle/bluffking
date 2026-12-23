//! What a player's Shark tip says about the online reads behind it
//! ([`super::adapt`]): the strongest read that entered the decision, and the
//! same decision with every such read at zero. The tip shows the difference
//! only when the two actions differ, so the text cannot disagree with the
//! decision.
use super::{
    hand_features::{draw_strength, made_hand_bucket, MadeHand},
    table_decision_with_postflop, DecisionContext, OpponentModel, SquidRead,
};
pub use crate::tournaments::table::ClientAction;
use engine::{PlayerAction, Street};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The wager this seat faces: how that player's wagers of this kind ended
    /// (`up` = mostly taken unanswered, down = mostly good when called).
    Line,
    /// Folds to the bots' raises and all-ins against what they assume.
    Fold,
    /// Re-raises of the bots' raises against what they assume.
    Reraise,
    /// Any other read of this player (opening bets, earlier calls, tabled hands, side pots).
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct HintRead {
    /// The player the read is of.
    pub seat: u8,
    pub kind: Kind,
    /// Above (`true`) or below what Shark assumes of an unread player.
    pub up: bool,
}

/// Whether the action a player took is the tip it was shown: the same
/// action, and a raise within a tenth of the tip's size.
pub(crate) fn matches(tip: ClientAction, fact: &engine::game::StreetActionFact) -> bool {
    let passive = matches!(fact.action, PlayerAction::Fold | PlayerAction::Check);
    match tip {
        ClientAction::Fold => fact.action == PlayerAction::Fold,
        ClientAction::Check => fact.action == PlayerAction::Check,
        ClientAction::Call => !passive && !fact.increased_bet && fact.stack_after.0 > 0,
        ClientAction::AllIn => !passive && fact.stack_after.0 == 0,
        ClientAction::Raise { to } => {
            fact.increased_bet
                && fact.stack_after.0 > 0
                && u64::from(fact.committed_to.0.abs_diff(to)) * 10 <= u64::from(to)
        }
    }
}

/// How Shark's range policy classes the cards it holds, one character.
/// Preflop, the hand's place in the opening order: `1` top 5%, `2` top 10%,
/// `3` top 20%, `4` top 35%, `5` top half, `6` the rest. Postflop, the made
/// hand: `F` full house or better, `S` trips, a straight or a flush, `T` two
/// pair, `P` one pair, `W` a weak made hand, `B` only what the board makes,
/// `A` nothing; before the river a hand below one pair with a draw is `C`
/// (flush draw with a straight draw), `D` (flush or open-ended draw) or `G`
/// (gutshot).
pub fn hand_code(ctx: &DecisionContext<'_>) -> char {
    if ctx.street == Street::Preflop {
        let place = super::adapt::hand_place(ctx.hole);
        return match place {
            p if p <= 0.05 => '1',
            p if p <= 0.10 => '2',
            p if p <= 0.20 => '3',
            p if p <= 0.35 => '4',
            p if p <= 0.50 => '5',
            _ => '6',
        };
    }
    let made = made_hand_bucket(ctx.hole, ctx.board);
    if made < MadeHand::OnePair && ctx.street != Street::River {
        match draw_strength(ctx.hole, ctx.board) {
            12.. => return 'C',
            8.. => return 'D',
            4.. => return 'G',
            _ => {}
        }
    }
    match made {
        MadeHand::StraightFlushPlus => 'F',
        MadeHand::TripsPlus => 'S',
        MadeHand::TwoPair => 'T',
        MadeHand::OnePair => 'P',
        MadeHand::WeakMade => 'W',
        MadeHand::BoardMade => 'B',
        MadeHand::Air => 'A',
    }
}

/// The largest online read in `ctx`, `None` when every one is zero.
pub fn strongest(ctx: &DecisionContext<'_>) -> Option<HintRead> {
    let mut best: Option<(f64, HintRead)> = None;
    let mut offer = |seat: Option<u8>, kind: Kind, value: f64| {
        let Some(seat) = seat else { return };
        if value.is_finite() && value != 0.0 && best.is_none_or(|(b, _)| value.abs() > b) {
            best = Some((
                value.abs(),
                HintRead {
                    seat,
                    kind,
                    up: value > 0.0,
                },
            ));
        }
    };
    offer(ctx.last_aggressor_seat, Kind::Line, ctx.line_pressure);
    offer(
        ctx.last_aggressor_seat,
        Kind::Other,
        super::call_results::read(ctx),
    );
    offer(ctx.last_aggressor_seat, Kind::Other, ctx.token_call_result);
    let depth = (ctx.street == Street::Preflop).then(|| super::preflop_raise_depth(ctx));
    for read in &ctx.squid_defense.reads {
        let seat = Some(read.seat);
        offer(seat, Kind::Other, read.open_pressure);
        let r = read.raise;
        offer(seat, Kind::Fold, r.fold);
        offer(seat, Kind::Fold, r.shove_fold);
        // The same opponent may defend the blinds tightly but call most
        // re-raises. Only describe the response relevant to this price.
        match depth {
            Some(0) if ctx.num_callers_so_far == 0 => {
                if read.seat == ctx.bb_seat {
                    offer(seat, Kind::Fold, r.big_blind_fold);
                } else if read.seat == ctx.sb_seat {
                    offer(seat, Kind::Fold, r.small_blind_fold);
                }
            }
            Some(0)
                if ctx
                    .street_actions
                    .contains(&(read.seat, PlayerAction::Call)) =>
            {
                offer(seat, Kind::Fold, r.iso_fold);
            }
            Some(1) if super::preflop_opener_seat(ctx) == seat => {
                offer(seat, Kind::Fold, r.three_bet_fold);
            }
            Some(2..) if ctx.last_aggressor_seat == seat => {
                offer(seat, Kind::Fold, r.four_bet_fold);
                offer(seat, Kind::Reraise, r.four_bet_reraise);
                offer(seat, Kind::Other, r.four_bet_shown);
            }
            _ => {}
        }
        offer(seat, Kind::Reraise, r.reraise);
    }
    best.map(|(_, read)| read)
}

/// Set every online read in `ctx` to zero: Shark against unread players.
pub fn clear(ctx: &mut DecisionContext<'_>) {
    ctx.line_pressure = 0.0;
    ctx.open_pressure = 0.0;
    ctx.token_call_result = 0.0;
    ctx.call_feedback.result = Default::default();
    ctx.squid_defense.contest = 0.0;
    for read in &mut ctx.squid_defense.reads {
        *read = SquidRead::prior(read.seat);
    }
}

/// Run the table policy for one holding. The caller supplies a fresh context
/// and the same RNG seed for each side of a comparison. There is no wait for
/// optional in-hand solves. The neutral run also removes the frequency model.
pub(crate) fn recommend(
    ctx: &mut DecisionContext<'_>,
    model: &OpponentModel<'_>,
    neutral: bool,
) -> Option<(ClientAction, Option<HintRead>, char, &'static str)> {
    let empty;
    let unread;
    let (model, read) = if neutral {
        clear(ctx);
        empty = Default::default();
        unread = OpponentModel::new(&empty);
        (&unread, None)
    } else {
        (model, strongest(ctx))
    };
    let hand = hand_code(ctx);
    let (decided, _, source) = table_decision_with_postflop(ctx, Some(model), None);
    // A free decision is a check, and a covering call consumes the stack.
    let action = match decided {
        PlayerAction::Fold | PlayerAction::Check | PlayerAction::Call if ctx.to_call.0 == 0 => {
            ClientAction::Check
        }
        PlayerAction::Fold => ClientAction::Fold,
        PlayerAction::Check | PlayerAction::Call if ctx.to_call.0 >= ctx.stack_chips => {
            ClientAction::AllIn
        }
        PlayerAction::Check | PlayerAction::Call => ClientAction::Call,
        PlayerAction::Raise { amount }
            if amount.0 < ctx.stack_chips.saturating_add(ctx.committed_this_street.0) =>
        {
            ClientAction::Raise { to: amount.0 }
        }
        PlayerAction::Raise { .. } | PlayerAction::AllIn => ClientAction::AllIn,
        PlayerAction::Blind { .. } => return None,
    };
    Some((action, read, hand, source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::{shark::tests::opening, OpponentStats, SeatPublic};
    use engine::{card::parse_card, BoardCards, Chips};
    use rand::{rngs::StdRng, RngCore, SeedableRng};
    use std::collections::HashMap;

    #[test]
    fn recommendation_matches_shark_and_neutral_forgets_both_sources_of_reads() {
        let [a, b, c, d, e] = ["As", "Kd", "Qh", "Jc", "Ts"].map(|s| parse_card(s).unwrap());
        let board = BoardCards {
            flop: Some([a, b, c]),
            turn: Some(d),
            river: Some(e),
        };
        let seats = [0, 1].map(|seat| SeatPublic {
            seat,
            stack: 200,
            ..Default::default()
        });
        let user = uuid::Uuid::from_u128(1);
        let mut stats = OpponentStats {
            profile_owner: Some(user),
            hands: 30,
            vpip_hands: 25,
            ..Default::default()
        };
        for _ in 0..30 {
            stats.observe_river_half_pot(2, true);
        }
        let by_seat = HashMap::from([(1, stats)]);
        let mut model = OpponentModel::new(&by_seat);
        model.river_responder = Some((1, user));
        let mut read = SquidRead::observed(1, &stats);
        read.open_pressure = 0.3;

        // Locked board. The matched responder's folds make the half-pot
        // raise profitable. The identical spot without a read checks.
        let mut rng = StdRng::seed_from_u64(4);
        let mut live = opening(&mut rng, &board, &seats);
        live.squid_defense.reads.push(read);
        let (played, _, source) = table_decision_with_postflop(&mut live, Some(&model), None);
        assert_eq!(played, PlayerAction::Raise { amount: Chips(50) });
        let mut hint_rng = StdRng::seed_from_u64(4);
        let mut hint = opening(&mut hint_rng, &board, &seats);
        hint.squid_defense.reads.push(read);
        let (action, why, hand, via) = recommend(&mut hint, &model, false).unwrap();
        assert_eq!(action, ClientAction::Raise { to: 50 });
        assert_eq!(
            why,
            Some(HintRead {
                seat: 1,
                kind: Kind::Other,
                up: true
            })
        );
        assert_eq!((hand, via), (hand_code(&live), source));
        assert_eq!(hint.rng.next_u64(), live.rng.next_u64());

        let mut rng = StdRng::seed_from_u64(4);
        let mut neutral = opening(&mut rng, &board, &seats);
        neutral.squid_defense.reads.push(read);
        assert_ne!(read.width, SquidRead::prior(1).width);
        assert_eq!(
            recommend(&mut neutral, &model, true),
            Some((ClientAction::Check, None, hand, "split_board"))
        );
        assert_eq!(
            neutral.squid_defense.reads[0].width,
            SquidRead::prior(1).width
        );
        assert_eq!(strongest(&neutral), None);
    }

    #[test]
    fn preflop_explanation_matches_the_blind_limper_or_opener_at_this_price() {
        let board = BoardCards::default();
        let mut rng = StdRng::seed_from_u64(5);
        let mut ctx = opening(&mut rng, &board, &[]);
        ctx.street = Street::Preflop;
        ctx.sb_seat = 1;
        ctx.bb_seat = 2;
        let mut read = SquidRead::prior(2);
        read.raise.big_blind_fold = 0.2;
        read.raise.small_blind_fold = -0.3;
        read.raise.iso_fold = 0.4;
        read.raise.three_bet_fold = -0.5;
        read.raise.four_bet_fold = 0.6;
        ctx.squid_defense.reads.push(read);
        let fold = |seat, up| {
            Some(HintRead {
                seat,
                kind: Kind::Fold,
                up,
            })
        };
        assert_eq!(strongest(&ctx), fold(2, true));
        ctx.squid_defense.reads[0].seat = 1;
        assert_eq!(strongest(&ctx), fold(1, false));
        ctx.num_callers_so_far = 1;
        ctx.street_actions = &[(1, PlayerAction::Call)];
        assert_eq!(strongest(&ctx), fold(1, true));
        ctx.num_callers_so_far = 0;
        ctx.street_actions = &[(1, PlayerAction::Raise { amount: Chips(5) })];
        ctx.last_aggressor_seat = Some(1);
        assert_eq!(strongest(&ctx), fold(1, false));
    }
}
