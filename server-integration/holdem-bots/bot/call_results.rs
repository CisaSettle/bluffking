//! What the bots' flop and turn calls without a hand, and with one pair,
//! really return, per player.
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
//! A pair of the bot's own is read the same way, in two classes of its
//! own: a pair below the board's top card, and top pair or an overpair. The
//! line reads narrow the bettor's range by a bounded share, and a pair kept
//! paying a player whose bets were nearly all made hands after those reads
//! had reached their limit. Prod 2026-12-18..22, the same player at nine-
//! seat tables: 226 first flop and turn calls with one pair lost 4,344 bb
//! from the call to the end of the hand (below top pair −14 ± 6 bb a call,
//! top pair −32 ± 25) while the same calls against everyone else returned
//! +3 ± 2 and +28 ± 5. One of these calls can win or lose several pots, so
//! a pair's read is the player's own alone (the population's says nothing
//! about him), moves at a quarter of the step of a call without a hand, and
//! acts only past [`PAIR_BAND`]: on five days of every player's calls that
//! bar turned down 45 calls against this player and 9 against all others.
//! Past it the call is folded whatever its estimate. A pair with a flush
//! draw or an open-ender, and two pair or better, are left to the line
//! reads. A call
//! the side value made is weighed here too, with that value in both the
//! estimate and the result.
//!
//! Inputs are the bot's own cards, the board, public stacks and actions and
//! the settled chip result; no opponent card and no action-RNG draw.

use super::squid_defense::{call_field, showdown, CallField, WAITING_FACTOR};
use super::*;
use crate::bot_adapt::Game;
use uuid::Uuid;

/// Result cells 104 (flop) and 105 (turn) of calls without a hand.
const LINE_BASE: u8 = 104;
/// Result cells 124–127: a pair below top pair (flop, turn), then top pair
/// or an overpair (flop, turn).
const PAIR_LINE_BASE: u8 = 124;
/// A result is stored as a share of this many prizes, so a call that went
/// on to win or lose a later, bigger pot still counts in proportion.
pub(crate) const SPAN: f64 = 2.0;
/// A read smaller than this counts as none: what is left of a faded read.
pub(crate) const NOISE: f64 = 0.01;
/// Step of a scored call, in steps of an ordinary result cell: these calls
/// are a few a day against one player, and each says about as much.
pub(crate) const CALL_WEIGHT: f64 = 2.0;
/// Step of a scored call with one pair: several times as frequent, and one
/// result swings further. A memory of about seventy calls.
const PAIR_CALL_WEIGHT: f64 = 0.5;
/// A pair's read acts only at a shortfall of this share of what the calls
/// played for: a bar that one player's sustained results reach and the
/// spread of anyone else's does not.
const PAIR_BAND: f64 = 0.15;

/// The calling hands that are read, each with its own result cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// No pair of its own and no flush draw or open-ender.
    NoHand = 0,
    /// One pair of its own below the board's top card.
    LowPair = 1,
    /// Top pair or an overpair.
    TopPair = 2,
}

/// Number of [`Class`]es.
pub const CLASSES: usize = 3;

impl Class {
    const ALL: [Self; CLASSES] = [Self::NoHand, Self::LowPair, Self::TopPair];

    fn weight(self) -> f64 {
        match self {
            Self::NoHand => CALL_WEIGHT,
            Self::LowPair | Self::TopPair => PAIR_CALL_WEIGHT,
        }
    }
}

/// The read a decision is given and the call it reports back.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CallFeedback {
    /// How far the bots' recent calls of each [`Class`] against this
    /// human's wagers on this street returned less (negative) or more than
    /// their showdown estimate, as a share of what they played for
    /// ([`results`]). Zero leaves every decision unchanged.
    pub result: [f64; CLASSES],
    /// Set by the decision when it made such a call, or turned it down on
    /// `result`.
    pub note: Option<CallNote>,
}

/// A flop or turn call of a read [`Class`] that the decision made or turned
/// down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CallNote {
    /// The hand the call was made with.
    pub class: Class,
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

/// The read class of `hole` on `board`: `None` for two pair or better, for
/// a pair with a flush draw or an open-ender, and for a strong draw alone.
fn class(hole: HoleCards, board: &BoardCards) -> Option<Class> {
    if without_a_hand(hole, board) {
        return Some(Class::NoHand);
    }
    let own_pair = matches!(
        made_hand_bucket(hole, board),
        MadeHand::WeakMade | MadeHand::OnePair
    ) && !matches!(engine::rank_hand(&hole, board), HandRank::HighCard(_));
    if !own_pair || draw_strength(hole, board) >= 8 {
        return None;
    }
    Some(if has_top_pair_or_overpair(hole, board) {
        Class::TopPair
    } else {
        Class::LowPair
    })
}

fn line(street: Street, class: Class) -> Option<u8> {
    let street = match street {
        Street::Flop => 0,
        Street::Turn => 1,
        Street::Preflop | Street::River => return None,
    };
    Some(match class {
        Class::NoHand => LINE_BASE + street,
        Class::LowPair => PAIR_LINE_BASE + street,
        Class::TopPair => PAIR_LINE_BASE + 2 + street,
    })
}

fn game(squid: bool) -> Game {
    if squid {
        Game::HoldemSquid
    } else {
        Game::Holdem
    }
}

/// The reads of [`CallFeedback::result`] for a bot facing `user`'s wager on
/// `street`, one for each [`Class`]. Without a hand: the player's own,
/// topped up by the population's for a player the bots have met little,
/// zero within the noise band. With a pair: the player's own alone, and
/// zero until it falls short by [`PAIR_BAND`]. Zero before the flop and on
/// the river. Public: the decision picks the read of its own cards.
pub fn results(beans: bool, squid: bool, street: Street, user: Uuid) -> [f64; CLASSES] {
    Class::ALL.map(|class| {
        let Some(line) = line(street, class) else {
            return 0.0;
        };
        if class == Class::NoHand {
            let s = SPAN * crate::bot_adapt::pressure(game(squid), beans, line, Some(user));
            return if s.is_finite() && s.abs() >= NOISE {
                s
            } else {
                0.0
            };
        }
        let s = SPAN * crate::bot_adapt::personal_pressure(game(squid), beans, line, user);
        if s.is_finite() && s <= -PAIR_BAND {
            s
        } else {
            0.0
        }
    })
}

/// The read that applies to this decision's own cards, zero when its hand is
/// not a read class.
pub(super) fn read(ctx: &DecisionContext<'_>) -> f64 {
    class(ctx.hole, ctx.board).map_or(0.0, |class| ctx.call_feedback.result[class as usize])
}

/// Record how a call ended for the bot against its estimate: its stack at
/// the end of the hand (`end`, less runout `luck`) against the stack it
/// called from, plus the side value when it `won` the pot that pays it.
pub fn observe(beans: bool, call: &ScoredCall, end: i64, luck: f64, won: bool) {
    let note = call.note;
    let Some(line) = line(call.street, note.class) else {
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
        note.class.weight(),
    );
}

/// Count a call the read turned down as one whose estimate held, at one
/// ordinary step. Without it a player whose read stopped every such call
/// would never be measured again; with it a strong read is tested again
/// after some seventy passes.
pub fn observe_pass(beans: bool, squid: bool, street: Street, class: Class, user: Uuid) {
    if let Some(line) = line(street, class) {
        let weight = class.weight() / CALL_WEIGHT;
        crate::bot_adapt::observe_result_weighted(game(squid), beans, line, user, 0.0, weight);
    }
}

/// Review a strategy's flop or turn call of a wager with a hand of a read
/// [`Class`] and with chips left behind: note it for scoring, and fold it
/// while such calls against this player fall short of their estimate by
/// more than this one is estimated to be worth (a pair: by [`PAIR_BAND`]).
/// Any other action is unchanged, and so is every call at a read of zero or
/// better.
pub(super) fn review(ctx: &mut DecisionContext<'_>, action: PlayerAction) -> PlayerAction {
    ctx.call_feedback.note = None;
    if !matches!(action, PlayerAction::Call)
        || !matches!(ctx.street, Street::Flop | Street::Turn)
        || ctx.to_call.0 == 0
        || ctx.to_call.0 >= ctx.stack_chips
        || ctx.all_in_evidence.is_some()
        || !ctx.table.is_known()
    {
        return action;
    }
    let Some(class) = class(ctx.hole, ctx.board) else {
        return action;
    };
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
    let result = ctx.call_feedback.result[class as usize];
    // A pair's read is zero until it passes its bar, and then decides alone.
    let short = class != Class::NoHand || edge + result * prize < 0.0;
    let called = !(result.is_finite() && result < 0.0 && short);
    ctx.call_feedback.note = Some(CallNote {
        class,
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{Card, Rank, Suit};

    fn card(rank: Rank, suit: Suit) -> Card {
        Card { rank, suit }
    }

    fn board(flop: [Card; 3]) -> BoardCards {
        BoardCards {
            flop: Some(flop),
            turn: None,
            river: None,
        }
    }

    fn hole(a: Card, b: Card) -> HoleCards {
        HoleCards { card1: a, card2: b }
    }

    #[test]
    fn each_class_reads_its_own_cells() {
        let dry = board([
            card(Rank::King, Suit::Spades),
            card(Rank::Eight, Suit::Diamonds),
            card(Rank::Three, Suit::Clubs),
        ]);
        let of = |a, b| class(hole(a, b), &dry);
        assert_eq!(
            of(
                card(Rank::Queen, Suit::Hearts),
                card(Rank::Jack, Suit::Hearts)
            ),
            Some(Class::NoHand)
        );
        assert_eq!(
            of(
                card(Rank::Eight, Suit::Hearts),
                card(Rank::Seven, Suit::Hearts)
            ),
            Some(Class::LowPair)
        );
        assert_eq!(
            of(
                card(Rank::Nine, Suit::Hearts),
                card(Rank::Nine, Suit::Clubs)
            ),
            Some(Class::LowPair)
        );
        assert_eq!(
            of(
                card(Rank::King, Suit::Hearts),
                card(Rank::Jack, Suit::Hearts)
            ),
            Some(Class::TopPair)
        );
        assert_eq!(
            of(card(Rank::Ace, Suit::Hearts), card(Rank::Ace, Suit::Clubs)),
            Some(Class::TopPair)
        );
        // Two pair and a set are left to the line reads.
        assert_eq!(
            of(
                card(Rank::King, Suit::Hearts),
                card(Rank::Eight, Suit::Hearts)
            ),
            None
        );
        assert_eq!(
            of(
                card(Rank::Three, Suit::Hearts),
                card(Rank::Three, Suit::Diamonds)
            ),
            None
        );
        // A backdoor draw changes nothing; a pair with a flush draw is left
        // to the line reads too.
        let wet = board([
            card(Rank::King, Suit::Spades),
            card(Rank::Eight, Suit::Spades),
            card(Rank::Three, Suit::Clubs),
        ]);
        assert_eq!(
            class(
                hole(
                    card(Rank::Ace, Suit::Spades),
                    card(Rank::Eight, Suit::Hearts)
                ),
                &wet
            ),
            Some(Class::LowPair)
        );
        assert_eq!(
            class(
                hole(
                    card(Rank::Eight, Suit::Hearts),
                    card(Rank::Two, Suit::Spades)
                ),
                &board([
                    card(Rank::King, Suit::Spades),
                    card(Rank::Eight, Suit::Spades),
                    card(Rank::Three, Suit::Spades),
                ])
            ),
            None
        );

        let mut lines: Vec<u8> = Class::ALL
            .into_iter()
            .flat_map(|c| [line(Street::Flop, c), line(Street::Turn, c)])
            .flatten()
            .collect();
        assert_eq!(lines, [104, 105, 124, 125, 126, 127]);
        lines.dedup();
        assert_eq!(lines.len(), 6);
        for c in Class::ALL {
            assert_eq!(line(Street::Preflop, c), None);
            assert_eq!(line(Street::River, c), None);
        }
    }

    #[test]
    fn a_pair_falling_short_reads_only_its_own_class() {
        let user = Uuid::from_u128(0x5041_4952_4341_4c4c);
        let call = |class| ScoredCall {
            seat: 1,
            street: Street::Flop,
            user,
            squid: false,
            stack_before: 10_000,
            note: CallNote {
                class,
                prize: 1_000.0,
                side: 0.0,
                edge: 200.0,
                called: true,
            },
        };
        assert_eq!(results(true, false, Street::Flop, user), [0.0; CLASSES]);
        // Each top-pair call was estimated at +200 and lost 1,400 by the end.
        for n in 0..80 {
            if n == 5 {
                // A few bad results are within anyone's spread.
                assert_eq!(results(true, false, Street::Flop, user), [0.0; CLASSES]);
            }
            observe(true, &call(Class::TopPair), 8_600, 0.0, false);
        }
        let read = results(true, false, Street::Flop, user);
        assert!(read[Class::TopPair as usize] < -0.5, "{read:?}");
        // The population's share of those results reads on nobody else.
        let other = Uuid::from_u128(0x5041_4952_4f54_4845);
        assert_eq!(results(true, false, Street::Flop, other), [0.0; CLASSES]);
        assert!(read[Class::LowPair as usize].abs() < NOISE, "{read:?}");
        assert!(read[Class::NoHand as usize].abs() < NOISE, "{read:?}");
        assert_eq!(results(true, false, Street::Turn, user), [0.0; CLASSES]);
        assert_eq!(results(true, true, Street::Flop, user), [0.0; CLASSES]);
        // Passes fade the read back towards the call.
        for _ in 0..400 {
            observe_pass(true, false, Street::Flop, Class::TopPair, user);
        }
        assert_eq!(results(true, false, Street::Flop, user), [0.0; CLASSES]);
    }
}
