//! What a player's Shark tip says about the online reads behind it
//! ([`super::adapt`]): the strongest read that entered the decision, and the
//! same decision with every such read at zero. The tip shows the difference
//! only when the two actions differ, so the text cannot disagree with the
//! decision.
use super::{
    adapt::RaiseRead,
    hand_features::{draw_strength, made_hand_bucket, MadeHand},
    DecisionContext,
};
use engine::Street;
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
        ctx.call_feedback.result,
    );
    offer(ctx.last_aggressor_seat, Kind::Other, ctx.token_call_result);
    for read in &ctx.squid_defense.reads {
        let seat = Some(read.seat);
        offer(seat, Kind::Other, read.open_pressure);
        let r = read.raise;
        offer(seat, Kind::Fold, r.fold);
        offer(seat, Kind::Fold, r.shove_fold);
        offer(seat, Kind::Fold, r.four_bet_fold);
        offer(seat, Kind::Reraise, r.reraise);
        offer(seat, Kind::Reraise, r.four_bet_reraise);
        offer(seat, Kind::Other, r.four_bet_shown);
    }
    best.map(|(_, read)| read)
}

/// Set every online read in `ctx` to zero: Shark against unread players.
pub fn clear(ctx: &mut DecisionContext<'_>) {
    ctx.line_pressure = 0.0;
    ctx.open_pressure = 0.0;
    ctx.token_call_result = 0.0;
    ctx.call_feedback.result = 0.0;
    ctx.squid_defense.contest = 0.0;
    for read in &mut ctx.squid_defense.reads {
        read.open_pressure = 0.0;
        read.raise = RaiseRead::default();
    }
}
