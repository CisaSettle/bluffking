//! What the bots' flop and turn calls without a hand really return, per
//! player.
//!
//! The persona strategies continue against a flop or turn wager on a share
//! of their range or on a price, and the layers above them price a call on a
//! showdown share against the bettor's modelled range
//! ([`squid_defense::showdown`]) with a fixed part of it realised. A hand
//! with no pair of its own and no flush draw or open-ender — two high
//! cards, a gutshot — is the one that estimate misjudges most by player: it
//! is paid for by the pots it takes when the bettor gives up and the cards
//! that improve it, and returns next to nothing against a player who bets
//! again, the more so the deeper the stacks behind.
//!
//! Prod 2026-12-06..11, one player's six-seat gold-bean tables, stacks of
//! 200 to 2,000 big blinds: the bots called his flop bets 107 times with
//! such hands. Against his real cards the calls were worth +1,015 bb as
//! single decisions; he bet again four times in five, the callers folded
//! later three times in four, won 11% of the pots and lost 2,295 bb from
//! the call to the end of the hand (−21.5 ± 5.5 bb a call, on every day).
//! The same calls against two other frequent players lost 1 and 7 bb each.
//!
//! Every such call of a human's wager with chips behind is scored at
//! settlement into a result cell ([`crate::bot_adapt`]) of that player and
//! street: what the call returned from there to the end of the hand (chips
//! less runout luck, plus the pot's side value when it won it) less what
//! the showdown estimate said it was worth, as a share of what it played
//! for. While that average is a shortfall, the next such call against the
//! player is worth its estimate less the shortfall and is folded when
//! nothing is left; a call turned down fades the read by half a step, so
//! the bots return to the call and keep it only if it stopped falling
//! short. A read at zero or above changes nothing.
//!
//! Hands with a pair or a strong draw are left to the line reads: at these
//! depths one of their calls wins or loses several pots, and a short memory
//! of such results says nothing (the same week: 81 flop calls with a pair
//! below top pair, +6 ± 19 bb a call). A call the side value made is
//! weighed here too, with that value in both the estimate and the result.
//!
//! Inputs are the bot's own cards, the board, public stacks and actions and
//! the settled chip result; no opponent card and no action-RNG draw.

use super::squid_defense::{call_field, showdown, CallField, WAITING_FACTOR};
use super::*;
use crate::bot_adapt::Game;
use uuid::Uuid;

/// Result cells 104 (flop) and 105 (turn).
const LINE_BASE: u8 = 104;
/// A result is stored as a share of this many prizes, so a call that went
/// on to win or lose a later, bigger pot still counts in proportion.
pub(crate) const SPAN: f64 = 2.0;
/// A read smaller than this counts as none: what is left of a faded read.
pub(crate) const NOISE: f64 = 0.01;
/// Step of a scored call, in steps of an ordinary result cell: these calls
/// are a few a day against one player, and each says about as much.
pub(crate) const CALL_WEIGHT: f64 = 2.0;

/// The read a decision is given and the call it reports back.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CallFeedback {
    /// How far the bots' recent calls without a hand against this human's
    /// wagers on this street returned less (negative) or more than their
    /// showdown estimate, as a share of what they played for ([`result`]).
    /// Zero leaves every decision unchanged.
    pub result: f64,
    /// Set by the decision when it made such a call, or turned it down on
    /// `result`.
    pub note: Option<CallNote>,
}

/// A flop or turn call without a hand that the decision made or turned down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CallNote {
    /// The pot with the call in it plus the side value of winning it.
    pub prize: f64,
    /// The side value alone.
    pub side: f64,
    /// What the showdown estimate said the call was worth beyond its price.
    pub edge: f64,
    /// `false`: the strategy called and the player's earlier results turned
    /// the call down.
    pub called: bool,
}

/// A call to score at settlement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoredCall {
    pub seat: u8,
    pub street: Street,
    /// The human whose wager was called.
    pub user: Uuid,
    /// Whether the hand had a live side game (the reads are kept apart).
    pub squid: bool,
    /// The bot's stack before the call.
    pub stack_before: u32,
    pub note: CallNote,
}

/// No pair of its own (a pair on the board is everyone's), nothing better,
/// and no flush draw or open-ender.
fn without_a_hand(hole: HoleCards, board: &BoardCards) -> bool {
    let no_pair = matches!(
        made_hand_bucket(hole, board),
        MadeHand::Air | MadeHand::BoardMade
    ) || matches!(engine::rank_hand(&hole, board), HandRank::HighCard(_));
    no_pair && draw_strength(hole, board) < 8
}

fn line(street: Street) -> Option<u8> {
    match street {
        Street::Flop => Some(LINE_BASE),
        Street::Turn => Some(LINE_BASE + 1),
        Street::Preflop | Street::River => None,
    }
}

fn game(squid: bool) -> Game {
    if squid {
        Game::HoldemSquid
    } else {
        Game::Holdem
    }
}

/// The read of [`CallFeedback::result`] for a bot facing `user`'s wager on
/// `street`: the player's own, topped up by the population's for a player
/// the bots have met little. Zero before the flop, on the river and within
/// the noise band.
pub fn result(beans: bool, squid: bool, street: Street, user: Uuid) -> f64 {
    let Some(line) = line(street) else {
        return 0.0;
    };
    let s = SPAN * crate::bot_adapt::pressure(game(squid), beans, line, Some(user));
    if s.is_finite() && s.abs() >= NOISE {
        s
    } else {
        0.0
    }
}

/// Record how a call ended for the bot against its estimate: its stack at
/// the end of the hand (`end`, less runout `luck`) against the stack it
/// called from, plus the side value when it `won` the pot that pays it.
pub fn observe(beans: bool, call: &ScoredCall, end: i64, luck: f64, won: bool) {
    let note = call.note;
    let Some(line) = line(call.street) else {
        return;
    };
    if !(note.prize.is_finite()
        && note.prize > 0.0
        && note.side.is_finite()
        && note.edge.is_finite())
    {
        return;
    }
    let chips = end as f64 - luck - f64::from(call.stack_before);
    let value = chips + if won { note.side.max(0.0) } else { 0.0 };
    crate::bot_adapt::observe_result_weighted(
        game(call.squid),
        beans,
        line,
        call.user,
        (value - note.edge) / note.prize / SPAN,
        CALL_WEIGHT,
    );
}

/// Count a call the read turned down as one whose estimate held, at half
/// the step of a scored call. Without it a player whose read stopped every
/// such call would never be measured again; with it a strong read is tested
/// again after some seventy passes.
pub fn observe_pass(beans: bool, squid: bool, street: Street, user: Uuid) {
    if let Some(line) = line(street) {
        crate::bot_adapt::observe_result(game(squid), beans, line, user, 0.0);
    }
}

/// Review a strategy's flop or turn call of a wager without a hand and with
/// chips left behind: note it for scoring, and fold it while such calls
/// against this player fall short of their estimate by more than this one
/// is estimated to be worth. Any other action is unchanged, and so is every
/// call at a read of zero or better.
pub(super) fn review(ctx: &mut DecisionContext<'_>, action: PlayerAction) -> PlayerAction {
    ctx.call_feedback.note = None;
    if !matches!(action, PlayerAction::Call)
        || !matches!(ctx.street, Street::Flop | Street::Turn)
        || ctx.to_call.0 == 0
        || ctx.to_call.0 >= ctx.stack_chips
        || ctx.all_in_evidence.is_some()
        || !ctx.table.is_known()
        || !without_a_hand(ctx.hole, ctx.board)
    {
        return action;
    }
    let live: Vec<&SeatPublic> = ctx
        .table
        .seats
        .iter()
        .filter(|s| s.seat != ctx.seat && !s.folded)
        .collect();
    // A wager that put its player all-in is the all-in model's to price.
    let bettor_has_chips = ctx
        .last_aggressor_seat
        .and_then(|seat| live.iter().find(|s| s.seat == seat))
        .is_some_and(|s| !s.all_in);
    if !bettor_has_chips {
        return action;
    }
    let call = ctx.to_call.0;
    let side = token_value(ctx);
    let Some(CallField {
        pot,
        aggressor,
        in_pot,
        unmodelled,
    }) = call_field(ctx, &live, call)
    else {
        return action;
    };
    let Some((win, share)) = showdown(ctx, &in_pot, aggressor, None) else {
        return action;
    };
    let realised = commitment::realised(
        commitment::street_index(ctx.street),
        f64::from(ctx.stack_chips - call),
        pot,
        false,
        share,
    );
    let factor = WAITING_FACTOR.powi(unmodelled as i32) * realised;
    let edge = factor * (share * pot + win * side) - f64::from(call);
    let prize = f64::from(ctx.pot.0) + f64::from(call) + side;
    let result = ctx.call_feedback.result;
    let called = !(result.is_finite() && result < 0.0 && edge + result * prize < 0.0);
    ctx.call_feedback.note = Some(CallNote {
        prize,
        side,
        edge,
        called,
    });
    if called {
        action
    } else {
        PlayerAction::Fold
    }
}
