//! Hold'em lines for the online counter-exploitation layer
//! ([`crate::bot_adapt`]) and the bounded ways every persona consumes them.
//!
//! A line is classified from one public wager increase by a human:
//!
//! | id | line |
//! |----|------|
//! | 0 | preflop first-in raise to ≤ 3 bb |
//! | 1 | preflop first-in raise to ≤ 6 bb |
//! | 2 | preflop first-in raise to ≤ 15 bb |
//! | 3 | preflop first-in raise above 15 bb, not all-in |
//! | 4 | preflop re-raise (3-bet or later), not all-in |
//! | 96–98 | preflop shove facing zero, one, or at least two full raises |
//! | 6–8 | flop opening bet: ≤ half pot, ≤ pot, overbet or all-in |
//! | 9–11 | turn, same sizes |
//! | 12–14 | river, same sizes except shoves |
//! | 80–95 | river shoves by effective call, raise and pot depth |
//! | 227–250 | large heads-up turn/river opens by size, initiative and mushroom prize |
//! | 251 | uncontested mushroom small-blind preflop open shoves |
//! | 15–23 | flop/turn/river raise over a wager, same sizes |
//! | 24–26 | a bot's own flop/turn/river opening bet into the human |
//! | 30 | the human's share of the token pots of squid rounds with bots |
//! | 31–33 | flop/turn/river big opening bet, in big blinds |
//! | 34–36 | flop/turn/river big raise over a wager, in big blinds |
//! | 37 | preflop 4-bet or later, not all-in |
//! | 40 + postflop line | same postflop wager in a 4-bet or larger pot |
//! | 104–105 | what the bots' flop/turn calls without a hand returned ([`super::call_results`]) |
//! | 124–127 | the same for calls with a pair below top pair (flop, turn) and with top pair or an overpair |
//! | 106–109 | big multiway opens: pot+ flop, pot+ turn by initiative, delayed river overbet |
//! | 110–116 | the human's answers to a bot's raise or preflop all-in ([`RaiseRead`]) |
//! | 117–119 | the human's answers to a bot's sized preflop 4-bet or later ([`RaiseRead`]) |
//! | 120–123 | the human's folds to a bot's blind steal, 3-bet and raise over a limp ([`RaiseRead`]) |
//! | 252 | the human's folds of a limp to a bot's raise above 12 bb ([`RaiseRead`]) |
//!
//! A big wager is read twice: under its pot-fraction line and under the big
//! line of its street. Pot fractions pool a half-pot bet of 5 bb with one of
//! 150 bb: a player who takes small pots with wide bets but puts big chips
//! in only with a hand had one mixed read while the bots paid the big pots
//! off. The big read leads where it has evidence; the
//! pot-fraction read fills in the rest. A large river opening bet short of
//! all-in can round up by one big blind and still share the pot-sized read.
//! Preflop sizes already have their own lines.
//! Big opening bets and raises also stay separate: pooling them let frequent
//! uncontested bets widen the read of a rare value raise. Retired cells 27–29
//! mixed both actions and cannot supply either new read.
//!
//! A raise is its own line: a player who bets wide and raises only made
//! hands otherwise gets one mixed read that can lead to too many calls.
//!
//! Preflop sizes are the raise-to total in big blinds (straddles and antes
//! are dead money, not part of the size). Postflop size is the wager increase
//! over the pot after calling. With pressure 0 every adjustment below is an
//! exact identity, so the base strategy is unchanged.

use super::DecisionContext;
use crate::bot_adapt::{Game, Observation, Outcome};
use engine::{PlayerAction, PlayerId, Street, StreetActionFact};
use rand::{rngs::StdRng, Rng, RngCore, SeedableRng};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const PREFLOP_OPEN_3BB: u8 = 0;
const PREFLOP_OPEN_6BB: u8 = 1;
const PREFLOP_OPEN_15BB: u8 = 2;
const PREFLOP_OPEN_LARGE: u8 = 3;
const PREFLOP_RERAISE: u8 = 4;
// Cell 5 pooled all three lines. Fresh cells learn only matching outcomes.
const PREFLOP_SHOVE_BASE: u8 = 96;
const POSTFLOP_BASE: u8 = 6;
const POSTFLOP_RAISE_BASE: u8 = 15;
const OPEN_BASE: u8 = 24;
const POT_SHARE: u8 = 30;
const BIG_BET_BASE: u8 = 31;
const BIG_RAISE_BASE: u8 = 34;
const PREFLOP_DEEP_RERAISE: u8 = 37;
const FOUR_BET_POT_OFFSET: u8 = 40;
// 100–103: result cells of the bots' token-priced calls against a human's
// wager, per street ([`observe_token_call`]).
const TOKEN_CALL_BASE: u8 = 100;
// 110–112: how a human answers a bot's flop/turn/river raise over the human's
// own wager — folds above the share the bots assume for a raise of that size
// ([`raise_fold_prior`]); 113–115: re-raises above [`RERAISE_PRIOR`]; 116:
// folds to a bot's preflop all-in above [`shove_fold_prior`]
// ([`observe_raise_responses`]).
const RAISE_FOLD_BASE: u8 = 110;
const RAISE_RERAISE_BASE: u8 = 113;
const SHOVE_FOLD: u8 = 116;
// 117: folds to a bot's preflop 4-bet or later that is not all-in, above
// [`FOUR_BET_FOLD_PRIOR`]; 118: re-raises of it above
// [`FOUR_BET_RERAISE_PRIOR`]; 119:
// how far down the hand order the hands tabled after continuing against it
// sit, above [`FOUR_BET_SHOWN_PRIOR`] ([`observe_raise_responses`]).
const FOUR_BET_FOLD: u8 = 117;
const FOUR_BET_RERAISE: u8 = 118;
const FOUR_BET_SHOWN: u8 = 119;
// 120/121: the big/small blind's folds to a bot's first-in open from the
// cutoff, the button or the small blind with nobody else in the pot, above
// the share the charts' own defence of that spot gives up
// ([`steal_fold_prior`]); 122: folds of a human opener to a bot's sized
// 3-bet above [`THREE_BET_FOLD_PRIOR`]; 123: folds of a human limper to a
// bot's raise over the limp above [`ISO_FOLD_PRIOR`]
// ([`observe_preflop_answers`]).
pub(crate) const STEAL_FOLD_BB: u8 = 120;
const STEAL_FOLD_SB: u8 = 121;
const THREE_BET_FOLD: u8 = 122;
const ISO_FOLD: u8 = 123;
/// The same limper's folds to a raise over it above [`ISO_LARGE_BB`] big
/// blinds: a player who calls the ordinary isolation size and gives the
/// limp up to a real raise is two different reads.
const ISO_FOLD_LARGE: u8 = 252;
/// A raise over limps to more than this many big blinds is a large one.
pub const ISO_LARGE_BB: f64 = 12.0;

const MUSHROOM_OPEN_SHOVE_FOLDS: u8 = 251;

// Lines 128–226 are the corresponding human wagers from the small blind
// when winning the main pot alone also wins other seats' planted chips.
fn wager_line(line: u8, mushroom_sb: bool) -> u8 {
    if mushroom_sb {
        128 + line
    } else {
        line
    }
}

// 80–95: strictly river all-ins. Separate opening bets, raises and four-bet pots.
fn river_shove_line(fact: &StreetActionFact, own_call: u32, four_bet_pot: bool) -> u8 {
    let price = fact.to_call_before.0;
    let raise = fact.amount.0.saturating_sub(price).min(own_call);
    let pot = u64::from(fact.pot_before.0) + u64::from(price);
    80 + 8 * u8::from(four_bet_pot)
        + 4 * u8::from(price > 0)
        + crate::bot_adapt::river_shove_size(u64::from(raise), pot)
}

/// Count only full voluntary raises. A straddle or short all-in does not
/// move the hand into a different postflop reading.
pub fn four_bet_pot(facts: &[StreetActionFact]) -> bool {
    facts.iter().filter(|fact| fact.full_raise).nth(2).is_some()
}

fn postflop_line(line: u8, four_bet_pot: bool) -> u8 {
    if four_bet_pot {
        line + FOUR_BET_POT_OFFSET
    } else {
        line
    }
}

/// The big line of `fact` on a postflop `street`: a wager increase of at
/// least [`super::commitment::START_BB`] big blinds.
fn big_line(street: Street, fact: &StreetActionFact, big_blind: u32) -> Option<u8> {
    let street = match street {
        Street::Preflop => return None,
        Street::Flop => 0,
        Street::Turn => 1,
        Street::River => 2,
    };
    let raise = f64::from(fact.amount.0.saturating_sub(fact.to_call_before.0));
    let base = if fact.to_call_before.0 > 0 {
        BIG_RAISE_BASE
    } else {
        BIG_BET_BASE
    };
    (fact.increased_bet && raise >= super::commitment::START_BB * f64::from(big_blind.max(1)))
        .then_some(base + street)
}

/// One grid for public opening frequencies, called river wagers and
/// settled line results. Raises use a different base and all-ins keep
/// their own classification.
pub(super) fn opening_size(street: Street, amount: u32, pot: u32, blinds: (u32, u32)) -> usize {
    let (small, big) = blinds;
    let (bet, pot) = (u64::from(amount), u64::from(pot));
    // Large pot-sized river bets can round up by one big blind.
    let near_pot = street == Street::River
        && bet <= pot + u64::from(big)
        && f64::from(amount) >= super::commitment::START_BB * f64::from(big.max(1));
    if bet > pot && !near_pot {
        return 2;
    }
    // The table's half-pot preset rounds to the nearest small blind.
    let step = u64::from(small.clamp(1, big.max(1)));
    let snapped_half = (pot + step) / (2 * step) * step;
    usize::from(bet > pot.div_ceil(2) && bet != snapped_half)
}

/// The line of `facts[index]` when it is a wager increase on `street`.
/// `all_in` = the actor had no chips behind after it.
fn line(
    street: Street,
    facts: &[StreetActionFact],
    index: usize,
    (small_blind, big_blind): (u32, u32),
    all_in: bool,
    four_bet_pot: bool,
) -> Option<u8> {
    let fact = facts.get(index).filter(|f| f.increased_bet)?;
    let street_index = match street {
        Street::Preflop => {
            let bb = u64::from(big_blind.max(1));
            let to = u64::from(fact.committed_to.0);
            return Some(if all_in {
                let depth = facts[..index]
                    .iter()
                    .filter(|f| f.full_raise)
                    .take(2)
                    .count();
                PREFLOP_SHOVE_BASE + depth as u8
            } else if fact.full_raise
                && facts[..index]
                    .iter()
                    .filter(|f| f.full_raise)
                    .nth(1)
                    .is_some()
            {
                PREFLOP_DEEP_RERAISE
            } else if facts[..index].iter().any(|f| f.increased_bet) {
                PREFLOP_RERAISE
            } else if to <= 3 * bb {
                PREFLOP_OPEN_3BB
            } else if to <= 6 * bb {
                PREFLOP_OPEN_6BB
            } else if to <= 15 * bb {
                PREFLOP_OPEN_15BB
            } else {
                PREFLOP_OPEN_LARGE
            });
        }
        Street::Flop => 0,
        Street::Turn => 1,
        Street::River => 2,
    };
    let raise = u64::from(fact.amount.0.saturating_sub(fact.to_call_before.0));
    let pot = u64::from(fact.pot_before.0) + u64::from(fact.to_call_before.0);
    let size = if all_in {
        2
    } else if fact.to_call_before.0 == 0 {
        opening_size(
            street,
            fact.amount.0,
            fact.pot_before.0,
            (small_blind, big_blind),
        ) as u8
    } else if raise > pot {
        2
    } else {
        u8::from(raise > pot.div_ceil(2))
    };
    let base = if fact.to_call_before.0 > 0 {
        POSTFLOP_RAISE_BASE
    } else {
        POSTFLOP_BASE
    };
    Some(postflop_line(base + 3 * street_index + size, four_bet_pot))
}

fn open_line(street: Street) -> Option<u8> {
    Some(match street {
        Street::Preflop => return None,
        Street::Flop => OPEN_BASE,
        Street::Turn => OPEN_BASE + 1,
        Street::River => OPEN_BASE + 2,
    })
}

fn game(squid: bool) -> Game {
    if squid {
        Game::HoldemSquid
    } else {
        Game::Holdem
    }
}

/// Source of online line and token reads at this table. Shark deviates for
/// this particular human; the other personas also use population experience.
/// `squid` = this bot's hand has a live side game; token shares are read in
/// squid rounds only and keep one cell.
pub fn player_pressure(
    persona: super::BotPersona,
    beans: bool,
    squid: bool,
    line: u8,
    user: Option<Uuid>,
) -> f64 {
    let game = game(squid && line != POT_SHARE);
    if persona == super::BotPersona::Shark {
        let own = user.map_or(0.0, |id| {
            crate::bot_adapt::personal_pressure(game, beans, line, id)
        });
        if line == POT_SHARE {
            // Token share has its own update scale and noise floor.
            own
        } else {
            // Keep only the directional pressure in excess of one maximal
            // result. An isolated pot cannot change Shark's wager strategy,
            // even when it updates both the size and big-wager lines.
            own.signum() * (own.abs() - crate::bot_adapt::SINGLE_LINE_UPDATE).max(0.0)
        }
    } else if line == MUSHROOM_OPEN_SHOVE_FOLDS {
        // This read is personal to Shark. Do not transfer folds across users.
        0.0
    } else {
        crate::bot_adapt::pressure(game, beans, line, user)
    }
}

/// Pressure on a bot's opening bet into this human on the current street.
pub fn opening_pressure(
    read: impl Fn(u8, Option<Uuid>) -> f64,
    street: Street,
    user: Option<Uuid>,
) -> f64 {
    let s = open_line(street).map_or(0.0, |line| read(line, user));
    if !s.is_finite() || s.abs() < DEAD_BAND {
        0.0
    } else {
        s
    }
}

/// Record one token pot of a squid round of `seats` players for a roster
/// human: `won` = the human was its sole main-pot winner.
pub fn observe_pot(beans: bool, seats: usize, user: Uuid, won: bool) {
    crate::bot_adapt::observe_share(Game::Holdem, beans, POT_SHARE, user, seats, won);
}

/// A share read below this is a fair share within its noise (about one
/// spread of the read at a fair share): no contest.
const CONTEST_FROM: f64 = 0.20;
/// The share read at which the contest is full: half a fair share above one.
const CONTEST_FULL: f64 = 0.50;

/// How far the humans still in the pot have been collecting more than one
/// seat's share of the token pots:
/// the highest read among them, mapped to `[0, 1]` between [`CONTEST_FROM`]
/// and [`CONTEST_FULL`]. `0.0` with no human in the pot, so pots among bots
/// keep the base pricing, and for a human at or below a fair share.
pub fn pot_contest(
    read: impl Fn(u8, Option<Uuid>) -> f64,
    humans: impl IntoIterator<Item = Option<Uuid>>,
) -> f64 {
    let s = humans
        .into_iter()
        .map(|user| read(POT_SHARE, user))
        .fold(0.0, f64::max);
    ((s - CONTEST_FROM) / (CONTEST_FULL - CONTEST_FROM)).clamp(0.0, 1.0)
}

/// Public context of the human whose bet is being answered.
#[derive(Default)]
pub struct Bettor {
    pub user: Option<Uuid>,
    pub mushroom_sb: bool,
    /// Public context for Shark at the decision. The reader reconstructs
    /// the field at the wager from the folds that followed it.
    pub spot: Option<WagerSpot>,
}

#[derive(Clone, Copy)]
pub struct WagerSpot {
    pub heads_up: bool,
    pub initiative: bool,
    pub flop_checked: bool,
}

impl WagerSpot {
    // 227–250 are heads-up turn/river bets, including mushroom small blinds.
    // Multiway 106–109 exclude those blinds, raises, shoves and four-bet pots.
    // The delayed overbet is a distinct opportunity to take the pot without
    // showdown, not evidence that the bettor actually held a bluff.
    fn line(self, size: u8, wager: &StreetActionFact, mushroom: bool) -> Option<u8> {
        if wager.stack_after == engine::Chips::ZERO || wager.to_call_before.0 > 0 {
            return None;
        }
        if self.heads_up {
            return (9..=14).contains(&size).then(|| {
                227 + (size - 9) + 6 * u8::from(self.initiative) + 12 * u8::from(mushroom)
            });
        }
        if mushroom || wager.amount < wager.pot_before {
            return None;
        }
        match size {
            6..=8 => Some(106),
            9..=11 => Some(107 + u8::from(self.initiative)),
            14 if self.flop_checked && self.initiative => Some(109),
            _ => None,
        }
    }
}

/// Pressure of the line a bot faces on this street: the street's last wager
/// increase, when a human made it. `human` returns the betting context for a
/// human player and `None` for a bot. `own_call` is what the bot itself can put in to call
/// (its stack caps it). River shove reads use that effective price. Other
/// wagers get the big-line read when the call reaches the big size.
pub fn facing_pressure(
    pressure: impl Fn(u8, Option<Uuid>) -> f64,
    street: Street,
    facts: &[StreetActionFact],
    blinds: (u32, u32),
    own_call: u32,
    four_bet_pot: bool,
    human: impl Fn(PlayerId) -> Option<Bettor>,
) -> f64 {
    let Some(index) = facts.iter().rposition(|f| f.increased_bet) else {
        return 0.0;
    };
    let Some(Bettor {
        user,
        mushroom_sb,
        spot,
    }) = human(facts[index].player_id)
    else {
        return 0.0;
    };
    let all_in = facts[index].stack_after == engine::Chips::ZERO;
    let read = |line| {
        let ordinary = pressure(line, user);
        if !mushroom_sb {
            return ordinary;
        }
        let matched = pressure(wager_line(line, true), user);
        let broad = matched + ordinary * (1.0 - matched.abs());
        // The same hands inform both reads. Never add them together or
        // override evidence that called shoves are value-heavy.
        if line == PREFLOP_SHOVE_BASE && broad >= 0.0 {
            broad.max(pressure(MUSHROOM_OPEN_SHOVE_FOLDS, user))
        } else {
            broad
        }
    };
    let s = if street == Street::River && all_in {
        read(river_shove_line(&facts[index], own_call, four_bet_pot))
    } else {
        let (_, big_blind) = blinds;
        let Some(size) = line(street, facts, index, blinds, all_in, four_bet_pot) else {
            return 0.0;
        };
        let s = read(size);
        // A big wager's own read leads; the pot-fraction read fills in the rest.
        let own_big =
            f64::from(own_call) >= super::commitment::START_BB * f64::from(big_blind.max(1));
        big_line(street, &facts[index], big_blind)
            .filter(|_| own_big)
            .map_or(s, |line| {
                let big = read(postflop_line(line, four_bet_pot));
                let broad = big + s * (1.0 - big.abs());
                // Later folds cannot turn a multiway wager into a heads-up one.
                let Some(route) = spot.and_then(|mut spot| {
                    spot.heads_up &= !facts[index + 1..]
                        .iter()
                        .any(|f| f.action == PlayerAction::Fold);
                    spot.line(size, &facts[index], mushroom_sb)
                }) else {
                    return broad;
                };
                // The same pots also inform the broad read. Blend the two
                // by the strength remaining after the one-result deduction.
                let matched = pressure(route, user);
                if matched.abs() < DEAD_BAND {
                    return broad;
                }
                // Shark subtracts one full result before reading the cell.
                // Let a saturated multiway sample carry the whole read even
                // when uncontested small pots pull the broad line the other way.
                let weight = if (106..=109).contains(&route) {
                    (matched.abs() / (1.0 - crate::bot_adapt::SINGLE_LINE_UPDATE)).min(1.0)
                } else {
                    matched.abs()
                };
                broad + weight * (matched - broad)
            })
    };
    // Decayed or barely-sampled reads play the base strategy exactly.
    if s.abs() < DEAD_BAND {
        0.0
    } else {
        s
    }
}

/// Pressure below this magnitude is treated as none.
const DEAD_BAND: f64 = 0.05;

/// A call a bot made only because winning the pot pays a side value (the
/// squid token, a bounty, planted chips): its chip strategy folded. Public
/// facts and the bot's own pricing at the moment of the call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TokenCall {
    pub seat: u8,
    pub street: Street,
    /// The human whose wager was called.
    pub user: Uuid,
    /// The bot's stack before the call.
    pub stack_before: u32,
    /// Everything the call played for: the pot with the call in it plus the
    /// side value, as [`squid_defense`](super::squid_defense) priced them.
    pub prize: f64,
    /// The side value alone.
    pub side: f64,
}

fn token_call_line(street: Street) -> u8 {
    TOKEN_CALL_BASE
        + match street {
            Street::Preflop => 0,
            Street::Flop => 1,
            Street::Turn => 2,
            Street::River => 3,
        }
}

/// Record how a token-priced call ended for the bot: its chips from the call
/// to the end of the hand (`end` less runout `luck`, against the stack it
/// called from) plus the side value when it won the pot that pays it, as a
/// share of what the call played for. The model that prices these calls
/// credits a showdown share against a modelled range; what a call really
/// returns against one player — later bets it cannot call, hands it pays off
/// — only shows in results. Prod 2026-12-06..11: the bots called one
/// player's 8 bb+ preflop raises 291 times with hands of the weaker half,
/// won 18–27% of those pots where the model expected about a third, and
/// lost 6,500 bb of chips on them.
pub fn observe_token_call(beans: bool, call: &TokenCall, end: i64, luck: f64, won: bool) {
    if !(call.prize.is_finite() && call.prize > 0.0 && call.side.is_finite()) {
        return;
    }
    let chips = end as f64 - luck - f64::from(call.stack_before);
    let value = chips + if won { call.side.max(0.0) } else { 0.0 };
    crate::bot_adapt::observe_result(
        Game::HoldemSquid,
        beans,
        token_call_line(call.street),
        call.user,
        value / call.prize,
    );
}

/// Count a token-priced call the bots turned down because of this read: a
/// break-even result, so the read fades by one step. Without it a player
/// whose read stopped every such call would never be measured again; with
/// it the bots come back to the call after a few dozen passes and keep it
/// only if it stopped losing.
pub fn observe_token_pass(beans: bool, street: Street, user: Uuid) {
    crate::bot_adapt::observe_result(Game::HoldemSquid, beans, token_call_line(street), user, 0.0);
}

/// Average result of the bots' recent token-priced calls against `user`'s
/// wagers on `street`, as a share of what those calls played for: negative
/// when they lost. The player's own read, topped up by the population's for
/// a player the bots have met little. `0.0` within the noise band.
pub fn token_call_result(beans: bool, street: Street, user: Option<Uuid>) -> f64 {
    let s = crate::bot_adapt::pressure(Game::HoldemSquid, beans, token_call_line(street), user);
    if !s.is_finite() || s.abs() < TOKEN_CALL_NOISE {
        0.0
    } else {
        s
    }
}

/// A result read smaller than this is one call's worth of evidence.
pub(crate) const TOKEN_CALL_NOISE: f64 = 0.03;

/// One dealt human's settled chips.
pub struct HumanResult {
    pub player: PlayerId,
    pub user: Uuid,
    pub start: u32,
    pub end: i64,
    pub awarded: u32,
    /// Pot winnings above their expectation over an automatic runout
    /// ([`runout_luck`]); 0 when betting reached the river or nobody showed.
    pub luck: f64,
    /// Side-game value (chips) of the pot this player took uncontested; the squid
    /// token a fold gives away with the pot. 0 without a live side game.
    pub token: f64,
    /// Other seats' planted chips this small blind can harvest.
    pub mushroom_prize: u64,
    /// Tabled a bluff at a river showdown ([`tabled_bluff`]).
    pub bluff: bool,
    /// The hole cards a showdown tabled for everyone; `None` when the hand
    /// was never shown.
    pub shown: Option<engine::HoleCards>,
}

/// One dealt bot's settled chips.
pub struct BotResult {
    pub player: PlayerId,
    pub start: u32,
    pub end: i64,
    pub awarded: u32,
    /// As [`HumanResult::luck`].
    pub luck: f64,
    /// As [`HumanResult::token`].
    pub token: f64,
}

/// Whether a hand tabled on this full board is a bluff: at least half of all
/// other holdings beat it. Value bets that run into a better hand are not.
/// Call it only with cards the showdown made public.
pub fn tabled_bluff(hole: engine::HoleCards, board: &engine::BoardCards) -> bool {
    beaten_by_fraction(hole, board, 0.5)
}

/// Compare only strictly better holdings, excluding the known cards.
pub(super) fn beaten_by_fraction(
    hole: engine::HoleCards,
    board: &engine::BoardCards,
    fraction: f64,
) -> bool {
    if board.count() != 5 {
        return false;
    }
    let known = board.iter().fold(super::all_in::mask(hole), |mask, c| {
        mask | super::all_in::card_bit(c)
    });
    let deck = super::terminal::unseen_cards(known);
    let eval = engine::eval::board_eval(board);
    let own = engine::eval::rank_with_board(&eval, &hole);
    let pairs = deck.len() * (deck.len() - 1) / 2;
    let threshold = (pairs as f64 * fraction).ceil() as usize;
    let (mut better, mut remaining) = (0, pairs);
    for (i, &a) in deck.iter().enumerate() {
        for &b in &deck[i + 1..] {
            let other = engine::eval::rank_with_board(&eval, &engine::HoleCards::new(a, b));
            better += usize::from(other > own);
            remaining -= 1;
            if better >= threshold {
                return true;
            }
            if better + remaining < threshold {
                return false;
            }
        }
    }
    better >= threshold
}

/// Boards sampled to price a preflop runout; flop and turn runouts are
/// enumerated exactly (at most 1,081 and 46 boards).
const RUNOUT_SAMPLES: usize = 1000;

/// Each showdown player's pot winnings minus their expected winnings over the
/// cards dealt after the betting ended, for a hand whose last wager came
/// before the river. A called pre-river all-in is decided by the runout, not
/// by the line: learning from the realised result read a wide shover who
/// sometimes outdrew a bot's better hand as a value line (`ContestedWon`
/// counts a win only, `ContestedLost` nothing), so the bots folded more
/// against exactly the players whose called shoves lose money. The lines are
/// judged on the equity each player had when the cards were all in.
/// Settlement-time only, from showdown cards that are public by then; never
/// used by a decision. Bounded: one evaluation per board and showdown player.
pub fn runout_luck(
    result: &engine::HandResult,
    streets: &[(Street, Vec<StreetActionFact>)],
) -> HashMap<u64, f64> {
    let mut luck = HashMap::new();
    let Some(last) = streets.iter().rposition(|(_, facts)| !facts.is_empty()) else {
        return luck;
    };
    let known = match streets[last].0 {
        Street::Preflop => 0,
        Street::Flop => 3,
        Street::Turn => 4,
        Street::River => return luck,
    };
    let board = result.board.all_cards();
    let players: Vec<(u64, engine::HoleCards)> = result
        .showdown
        .iter()
        .map(|entry| (entry.player_id.inner(), entry.hole_cards))
        .collect();
    let pots: Vec<(f64, Vec<usize>)> = result
        .pots
        .iter()
        .filter(|pot| !pot.is_refund)
        .map(|pot| {
            let contenders = players
                .iter()
                .enumerate()
                .filter(|(_, (id, _))| pot.eligible_player_ids.iter().any(|p| p.inner() == *id))
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            (f64::from(pot.amount.0), contenders)
        })
        .filter(|(amount, contenders)| *amount > 0.0 && !contenders.is_empty())
        .collect();
    if players.len() < 2 || board.len() != 5 || pots.is_empty() {
        return luck;
    }
    let card_bit = |c: engine::Card| 1u64 << (c.rank as u8 * 4 + c.suit as u8);
    let dead = players
        .iter()
        .flat_map(|(_, h)| [h.card1, h.card2])
        // Folded hands stay unknown: only tabled cards and the board are public.
        .chain(board[..known].iter().copied())
        .fold(0u64, |m, c| m | card_bit(c));
    let deck: Vec<engine::Card> = engine::Rank::ALL
        .iter()
        .flat_map(|&r| {
            engine::Suit::ALL
                .iter()
                .map(move |&s| engine::Card::new(r, s))
        })
        .filter(|c| dead & card_bit(*c) == 0)
        .collect();
    let mut expected = vec![0.0; players.len()];
    let mut boards = 0usize;
    let mut settle = |rest: &[engine::Card]| {
        let cards: Vec<engine::Card> = board[..known].iter().chain(rest).copied().collect();
        let full = engine::BoardCards {
            flop: Some([cards[0], cards[1], cards[2]]),
            turn: Some(cards[3]),
            river: Some(cards[4]),
        };
        let be = engine::eval::board_eval(&full);
        let ranks: Vec<_> = players
            .iter()
            .map(|(_, hole)| engine::eval::rank_with_board(&be, hole))
            .collect();
        for (amount, contenders) in &pots {
            let Some(best) = contenders.iter().map(|&i| ranks[i]).max() else {
                continue;
            };
            let winners: Vec<usize> = contenders
                .iter()
                .copied()
                .filter(|&i| ranks[i] == best)
                .collect();
            for i in &winners {
                expected[*i] += amount / winners.len() as f64;
            }
        }
        boards += 1;
    };
    match 5 - known {
        1 => deck.iter().for_each(|&c| settle(&[c])),
        2 => {
            for (i, &a) in deck.iter().enumerate() {
                for &b in &deck[i + 1..] {
                    settle(&[a, b]);
                }
            }
        }
        _ => {
            let mut rng = StdRng::seed_from_u64(0x5255_4e4f_5554);
            let mut deck = deck;
            for _ in 0..RUNOUT_SAMPLES {
                for k in 0..5 {
                    let j = rng.gen_range(k..deck.len());
                    deck.swap(k, j);
                }
                settle(&deck[..5]);
            }
        }
    }
    if boards == 0 {
        return luck;
    }
    for (i, (id, _)) in players.iter().enumerate() {
        let won: f64 = result
            .pots
            .iter()
            .filter(|pot| !pot.is_refund)
            .flat_map(|pot| pot.winners.iter())
            .filter(|w| w.player_id.inner() == *id)
            .map(|w| f64::from(w.amount_won.0))
            .sum();
        luck.insert(*id, won - expected[i] / boards as f64);
    }
    luck
}

// A raise itself answers the wager. Subsequent seats answer that raise.
fn direct_responses(after: &[StreetActionFact]) -> &[StreetActionFact] {
    after
        .iter()
        .position(|f| f.increased_bet)
        .map_or(after, |raise| &after[..=raise])
}

/// Record each human's lines of a settled hand: per street, the human's last
/// wager increase that at least one bot then answered; and each bot's opening
/// bets that a human answered. Public actions and chip results only.
#[allow(clippy::too_many_arguments)]
pub fn observe_hand(
    beans: bool,
    blinds: (u32, u32),
    streets: &[(Street, Vec<StreetActionFact>)],
    dealt: &[PlayerId],
    bot_squid: impl Fn(PlayerId) -> Option<bool>,
    humans: impl IntoIterator<Item = HumanResult>,
    bots: impl IntoIterator<Item = BotResult>,
) {
    let (_, big_blind) = blinds;
    let humans: Vec<HumanResult> = humans.into_iter().collect();
    observe_openings(beans, &bot_squid, big_blind, streets, dealt, &humans, bots);
    observe_raise_responses(beans, &bot_squid, blinds, streets, dealt, &humans);
    let bb = f64::from(big_blind.max(1));
    let four_bet_pot = streets
        .iter()
        .find(|(street, _)| *street == Street::Preflop)
        .is_some_and(|(_, facts)| self::four_bet_pot(facts));
    let folded: HashSet<PlayerId> = streets
        .iter()
        .flat_map(|(_, facts)| facts.iter())
        .filter(|f| f.action == PlayerAction::Fold)
        .map(|f| f.player_id)
        .collect();
    for h in humans {
        let risked = (i64::from(h.start) + i64::from(h.awarded) - h.end).max(0) as u64;
        if risked == 0 {
            continue;
        }
        // Judged on the equity at the all-in, not on how the runout fell.
        let net = h.end as f64 - f64::from(h.start) - h.luck;
        let took_pot = h.awarded > 0 && dealt.iter().all(|p| *p == h.player || folded.contains(p));
        for (street_index, (street, facts)) in streets.iter().enumerate() {
            let Some(index) = facts
                .iter()
                .rposition(|f| f.player_id == h.player && f.increased_bet)
            else {
                continue;
            };
            // The final stack can include a refund of an uncalled bet.
            let all_in = facts[index].stack_after == engine::Chips::ZERO;
            let Some(line) = line(*street, facts, index, blinds, all_in, four_bet_pot) else {
                continue;
            };
            // A later raise changes whose wager subsequent seats are answering.
            let direct = direct_responses(&facts[index + 1..]);
            let responses = direct.iter().filter(|f| f.player_id != h.player);
            let mut faced = [false; 2];
            let mut continued_scopes = [false; 2];
            let mut human_continued = false;
            for f in responses {
                let continued = f.action != PlayerAction::Fold;
                if let Some(squid) = bot_squid(f.player_id) {
                    faced[usize::from(squid)] = true;
                    continued_scopes[usize::from(squid)] |= continued;
                } else {
                    human_continued |= continued;
                }
            }
            let outcome = if !faced.contains(&true) {
                continue;
            } else if continued_scopes.contains(&true) {
                if net <= 0.0 {
                    // Earlier streets keep draws that are not bluffs.
                    if h.bluff && *street == Street::River {
                        Outcome::CaughtBluff
                    } else {
                        Outcome::ContestedLost
                    }
                } else if took_pot
                    || dealt
                        .iter()
                        .all(|p| bot_squid(*p).is_none() || folded.contains(p))
                {
                    // The bots continued here and folded to a later line:
                    // that later line carries the evidence, not this one
                    // (also when only another human paid the human off).
                    continue;
                } else {
                    Outcome::ContestedWon
                }
            } else if !human_continued && took_pot {
                Outcome::Uncontested
            } else {
                continue;
            };
            // What the bots' folds gave away includes the squid token. A 25 bb
            // bet into a 3 bb pot otherwise read as a tenth of its risk while
            // it took a token worth ten times the pot, so the line most used
            // against the bots never moved their defence. A call that loses
            // gives up the token either way: only folds carry it.
            let scopes = if matches!(outcome, Outcome::Uncontested) {
                faced
            } else {
                continued_scopes
            };
            let river_shove = *street == Street::River && all_in;
            let big = big_line(*street, &facts[index], big_blind)
                .map(|line| postflop_line(line, four_bet_pot));
            let mushroom = h.mushroom_prize > 0;
            let route = big.and_then(|_| {
                let prior = &streets[..street_index];
                let previous = prior.last()?.1.iter().rfind(|f| f.increased_bet);
                let initiative = previous.is_some_and(|f| f.player_id == h.player);
                let folds = prior
                    .iter()
                    .flat_map(|(_, actions)| actions)
                    .chain(&facts[..index])
                    .filter(|f| f.action == PlayerAction::Fold)
                    .count();
                let spot = WagerSpot {
                    heads_up: dealt.len() == folds + 2,
                    initiative,
                    flop_checked: prior.iter().any(|(s, actions)| {
                        *s == Street::Flop && !actions.iter().any(|f| f.increased_bet)
                    }),
                };
                spot.line(line, &facts[index], mushroom)
            });
            for squid in [false, true]
                .into_iter()
                .filter(|&s| scopes[usize::from(s)])
            {
                let net = match outcome {
                    Outcome::Uncontested if squid => net + h.token.max(0.0),
                    _ => net,
                };
                let net = if matches!(outcome, Outcome::Uncontested) {
                    net + h.mushroom_prize as f64
                } else {
                    net
                };
                let mut lines = [false; 4];
                let first = river_shove_line(&facts[index], 0, four_bet_pot);
                if river_shove && !human_continued {
                    for response in direct.iter().take_while(|f| !f.increased_bet).filter(|f| {
                        bot_squid(f.player_id) == Some(squid)
                            && f.to_call_before.0 > 0
                            && (matches!(outcome, Outcome::Uncontested)
                                || f.action != PlayerAction::Fold)
                    }) {
                        let call = response.to_call_before.0.min(response.stack_before.0);
                        let matched = river_shove_line(&facts[index], call, four_bet_pot);
                        lines[usize::from(matched - first)] = true;
                    }
                }
                let matched_lines = lines
                    .into_iter()
                    .enumerate()
                    .filter_map(|(size, matched)| matched.then_some(first + size as u8));
                let mut exposure = risked;
                if mushroom && line == PREFLOP_SHOVE_BASE && !human_continued {
                    // Learn whether the whole field folded once per hand, not
                    // once per seat. A call cools the read even if it lost.
                    // A rare positional line gets the fast result step (12%).
                    // With Shark's single-result deduction and dead band,
                    // even three consecutive folds leave the base play intact.
                    let steal = matches!(outcome, Outcome::Uncontested);
                    crate::bot_adapt::observe_result_weighted(
                        game(squid),
                        beans,
                        MUSHROOM_OPEN_SHOVE_FOLDS,
                        h.user,
                        if steal { 1.0 } else { -1.0 },
                        4.0,
                    );
                    if steal {
                        // Even the deepest responder cannot match this tail.
                        // to_call_before already accounts for its posted chips.
                        if let Some(refund) = direct
                            .iter()
                            .map(|f| f.to_call_before.0.saturating_sub(f.stack_before.0))
                            .min()
                        {
                            exposure = risked.saturating_sub(u64::from(refund));
                        }
                    }
                }
                let observation = Observation {
                    game: game(squid),
                    beans,
                    line,
                    user: h.user,
                    risked: exposure as f64 / bb,
                    net: net / bb,
                    outcome,
                };
                if let Some(route) = route.filter(|_| {
                    // One observation per hand and game, even with many callers.
                    direct.iter().any(|f| {
                        bot_squid(f.player_id) == Some(squid)
                            && f64::from(f.stack_before.0.min(f.to_call_before.0))
                                >= super::commitment::START_BB * bb
                    })
                }) {
                    // Price both folds and showdowns from the start of this
                    // bet. Prior contributions are already in the pot. A fold
                    // wins that pot plus any live bonus for the new bet alone.
                    let prior = f64::from(h.start.saturating_sub(facts[index].stack_before.0));
                    crate::bot_adapt::observe(Observation {
                        line: route,
                        risked: (risked as f64 - prior) / bb,
                        net: (net + prior) / bb,
                        ..observation
                    });
                }
                for line in [Some(line), big]
                    .into_iter()
                    .flatten()
                    .filter(|_| !river_shove)
                    .chain(matched_lines)
                    .map(|line| wager_line(line, mushroom))
                {
                    crate::bot_adapt::observe(Observation {
                        line,
                        ..observation
                    });
                }
            }
        }
    }
}

/// Share of its range a player gives up to a raise of `raise` more chips
/// when calling would make the pot `pot`. Measured on 2,133 bot raises over
/// a human's postflop wager (prod 2026-12-01..11, 515 players): humans fold
/// about half as often as the price the raise lays (8% to a raise of a
/// quarter of that pot, 17–21% to half, 20% to a whole one) and no more
/// often to anything larger (9–24%); they raised again 28–33% of the time
/// at the usual sizes. The bots had priced every raise as folding out half
/// of the range.
pub fn raise_fold_prior(raise: f64, pot: f64) -> f64 {
    if !(raise.is_finite() && pot.is_finite()) || raise <= 0.0 || pot < 0.0 {
        return 0.0;
    }
    (RAISE_FOLD_SCALE * raise / (pot + raise)).min(RAISE_FOLD_CAP)
}

/// Folds to a raise as a share of the raise's price, and their most; see
/// [`raise_fold_prior`].
const RAISE_FOLD_SCALE: f64 = 0.50;
const RAISE_FOLD_CAP: f64 = 0.22;
/// Share of the answers to a raise with chips behind that raise again.
pub const RERAISE_PRIOR: f64 = 0.25;

/// Share of hands each of `opponents` players folds to a preflop all-in at
/// the wider of the two calling widths a shove for a side prize is priced
/// at ([`super::mushroom::shove`]).
pub fn shove_fold_prior(opponents: usize) -> f64 {
    1.0 - SHOVE_CALL_WIDTH / (opponents.max(1) as f64).sqrt()
}

/// Calling width of a lone opponent of a preflop all-in in that pricing.
pub(super) const SHOVE_CALL_WIDTH: f64 = 0.60;

/// Share of its 3-betting range the 4-bet chart takes a player to give up
/// to a 4-bet of 2.3 times the 3-bet: the share at which its bluffs pay for
/// themselves. Measured on 763 such 4-bets by bots (prod 2026-12-01..11, 277
/// players), humans folded 4.5% of the time, called 52% and raised again
/// 43%; one player folded 28%, called 69% and raised again 3% over 36.
pub const FOUR_BET_FOLD_PRIOR: f64 = 0.45;

/// Share of the answers to such a 4-bet that raise again (43% of the 763
/// above). Nothing reads it without a read of the hands the player tables.
pub const FOUR_BET_RERAISE_PRIOR: f64 = 0.40;

/// Mean place in the hand order of a range that continues against a 4-bet
/// with the top [`FOUR_BET_CONTINUE_WIDTH`] of hands.
pub const FOUR_BET_SHOWN_PRIOR: f64 = FOUR_BET_CONTINUE_WIDTH / 2.0;

/// Share of all hands the bots take to continue against their 4-bet.
pub const FOUR_BET_CONTINUE_WIDTH: f64 = 0.05;

/// Where `hole` sits in the hand order the preflop ranges are cut from
/// ([`super::shark::shove_range_equity`]): the share of all hands ranked
/// ahead of the middle of its class, 0 for aces to 1 for the last class. A
/// range of the top `w` of hands averages `w / 2`.
pub fn hand_place(hole: engine::HoleCards) -> f64 {
    use super::ranges::{class_place, rfi_priority_order, OpenBucket};
    let (a, b) = (hole.card1.rank, hole.card2.rank);
    let class = (a.max(b), a.min(b), hole.card1.suit == hole.card2.suit);
    class_place(rfi_priority_order(OpenBucket::Button), class)
}

/// How one human has answered the bots' own raises, as differences from
/// what the bots assume (zero = as assumed; no history, a bot, tournaments).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RaiseRead {
    /// Folds to a raise over the human's wager on this street, above
    /// [`raise_fold_prior`].
    pub fold: f64,
    /// Re-raises of such a raise, above [`RERAISE_PRIOR`].
    pub reraise: f64,
    /// Folds to a preflop all-in, above [`shove_fold_prior`].
    pub shove_fold: f64,
    /// Folds to a sized preflop 4-bet or later, above
    /// [`FOUR_BET_FOLD_PRIOR`].
    pub four_bet_fold: f64,
    /// Re-raises of such a 4-bet, above [`FOUR_BET_RERAISE_PRIOR`].
    pub four_bet_reraise: f64,
    /// Mean place in the hand order ([`hand_place`]) of the hands tabled
    /// after continuing against such a 4-bet, above
    /// [`FOUR_BET_SHOWN_PRIOR`].
    pub four_bet_shown: f64,
    /// Folds from the big blind to a first-in open from the cutoff, the
    /// button or the small blind, above [`steal_fold_prior`].
    pub big_blind_fold: f64,
    /// The same from the small blind.
    pub small_blind_fold: f64,
    /// Folds of this player's open to a sized 3-bet, above
    /// [`THREE_BET_FOLD_PRIOR`].
    pub three_bet_fold: f64,
    /// Folds of this player's limp to a raise over it of at most
    /// [`ISO_LARGE_BB`] big blinds, above [`ISO_FOLD_PRIOR`].
    pub iso_fold: f64,
    /// The same of this player alone, without the population's share.
    pub iso_fold_own: f64,
    /// This player's own folds of a limp to a larger raise over it, above
    /// [`ISO_FOLD_PRIOR`].
    pub iso_fold_large: f64,
}

/// The read of `user`'s answers to the bots' raises on `street`: the
/// player's own, topped up by the population's. O(1), no I/O.
pub fn raise_read(beans: bool, squid: bool, street: Street, user: Option<Uuid>) -> RaiseRead {
    let read = |line| {
        let s = crate::bot_adapt::pressure(game(squid), beans, line, user);
        response_signal(s)
    };
    // The 4-bet cells are this player's alone: each is the player's average
    // difference from the assumed answer times the weight of the answers
    // seen (`1 - 0.97^n`), so a read sits between the assumption and the
    // player's own frequency by how much has been seen, and a player the
    // bots have not 4-bet reads zero.
    let own = |line| {
        let s = user.map_or(0.0, |id| {
            crate::bot_adapt::personal_pressure(game(squid), beans, line, id)
        });
        response_signal(s)
    };
    match postflop_index(street) {
        Some(i) => RaiseRead {
            fold: read(RAISE_FOLD_BASE + i),
            reraise: read(RAISE_RERAISE_BASE + i),
            ..RaiseRead::default()
        },
        None => RaiseRead {
            shove_fold: read(SHOVE_FOLD),
            four_bet_fold: own(FOUR_BET_FOLD),
            four_bet_reraise: own(FOUR_BET_RERAISE),
            four_bet_shown: own(FOUR_BET_SHOWN),
            big_blind_fold: read(STEAL_FOLD_BB),
            small_blind_fold: read(STEAL_FOLD_SB),
            three_bet_fold: read(THREE_BET_FOLD),
            iso_fold: read(ISO_FOLD),
            iso_fold_own: own(ISO_FOLD),
            iso_fold_large: own(ISO_FOLD_LARGE),
            ..RaiseRead::default()
        },
    }
}

/// A response read below this magnitude is one answer or less: none.
pub(crate) const RESPONSE_DEAD_BAND: f64 = 0.03;

pub(crate) fn response_signal(s: f64) -> f64 {
    if s.is_finite() && s.abs() >= RESPONSE_DEAD_BAND {
        s
    } else {
        0.0
    }
}

fn postflop_index(street: Street) -> Option<u8> {
    match street {
        Street::Preflop => None,
        Street::Flop => Some(0),
        Street::Turn => Some(1),
        Street::River => Some(2),
    }
}

/// A frequency the bots assume, moved by a response read of it and kept a
/// frequency.
pub(super) fn read_share(prior: f64, excess: f64) -> f64 {
    let excess = if excess.is_finite() { excess } else { 0.0 };
    (prior + excess).clamp(0.0, 1.0)
}

/// The chart's 4-bet bluff width against the player whose 3-bet it would
/// raise: in proportion to how often that player has folded to the bots'
/// 4-bets against the share the chart's bluffs need, at most doubled. No
/// read leaves it as it is.
pub(super) fn four_bet_bluff_pct(pct: f64, read: RaiseRead) -> f64 {
    if read.four_bet_fold == 0.0 {
        return pct;
    }
    let fold = read_share(FOUR_BET_FOLD_PRIOR, read.four_bet_fold);
    pct * (fold / FOUR_BET_FOLD_PRIOR).clamp(0.0, 2.0)
}

/// Whether `hole` is a value 4-bet against this player beyond the chart's
/// QQ+/AK: only once the hands the player tabled after continuing against
/// 4-bets sit further down the order than the assumed range, and only with
/// the equity against a range of that observed width that pays for the
/// times the player raises again. Against calls a 4-bet wins `2e - 1` of
/// its size and loses the size to a re-raise, so it needs
/// `e >= 1/2 + again / (2 * call)`, plus a margin for playing a larger pot
/// that grows with each of the `others` still in the hand. No read: never.
pub(super) fn four_bet_value(hole: engine::HoleCards, read: RaiseRead, others: usize) -> bool {
    if read.four_bet_shown <= 0.0 {
        return false;
    }
    let fold = read_share(FOUR_BET_FOLD_PRIOR, read.four_bet_fold);
    let again = read_share(FOUR_BET_RERAISE_PRIOR, read.four_bet_reraise);
    let call = 1.0 - fold - again;
    if call <= 0.0 {
        return false;
    }
    let need = 0.5 + again / (2.0 * call) + FOUR_BET_VALUE_MARGIN + 0.015 * others as f64;
    if need >= 1.0 {
        return false;
    }
    let width =
        (2.0 * (FOUR_BET_SHOWN_PRIOR + read.four_bet_shown)).clamp(FOUR_BET_CONTINUE_WIDTH, 1.0);
    f64::from(super::shark::shove_range_equity(hole, width).combined_pct) / 100.0 >= need
}

/// Equity a wider value 4-bet needs over its break-even against calls.
const FOUR_BET_VALUE_MARGIN: f64 = 0.04;

/// Each human's answer to a bot's raise over the human's own postflop wager
/// (fold, call or raise again, with nobody raising in between), and to a
/// bot's preflop all-in. The bots priced their raises as if every player
/// folded half of its range to any of them; a player who folds a fifth of
/// the time and raises again a third of the time was raised with draws and
/// weak pairs for whole deep stacks (prod 2026-11-26..12-11, one player:
/// 2 folds to 19 heads-up flop raises, 5 to 16 on the turn).
pub(super) fn observe_raise_responses(
    beans: bool,
    bot_squid: &impl Fn(PlayerId) -> Option<bool>,
    blinds: (u32, u32),
    streets: &[(Street, Vec<StreetActionFact>)],
    dealt: &[PlayerId],
    humans: &[HumanResult],
) {
    let user = |p: PlayerId| humans.iter().find(|h| h.player == p).map(|h| h.user);
    let mut folded: HashSet<PlayerId> = HashSet::new();
    for (street, facts) in streets {
        for (i, f) in facts.iter().enumerate() {
            if f.action == PlayerAction::Fold {
                folded.insert(f.player_id);
            }
            let Some(squid) = bot_squid(f.player_id).filter(|_| f.increased_bet) else {
                continue;
            };
            // Answers to this wager end where somebody raises it.
            let after = &facts[i + 1..];
            let direct = after
                .iter()
                .position(|g| g.increased_bet)
                .map_or(after, |raise| &after[..=raise]);
            let Some(street_index) = postflop_index(*street) else {
                if f.stack_after != engine::Chips::ZERO {
                    observe_four_bet_answer(beans, squid, f, &facts[..i], direct, humans);
                    observe_preflop_answers(
                        beans,
                        squid,
                        blinds,
                        dealt.len(),
                        f,
                        &facts[..i],
                        direct,
                        humans,
                    );
                    continue;
                }
                let opponents = dealt
                    .iter()
                    .filter(|p| **p != f.player_id && !folded.contains(p))
                    .count();
                let prior = shove_fold_prior(opponents);
                let mut seen = HashSet::new();
                for g in direct {
                    let Some(user) = user(g.player_id).filter(|_| seen.insert(g.player_id)) else {
                        continue;
                    };
                    let fold = f64::from(u8::from(g.action == PlayerAction::Fold));
                    crate::bot_adapt::observe_response(
                        game(squid),
                        beans,
                        SHOVE_FOLD,
                        user,
                        fold - prior,
                    );
                }
                continue;
            };
            if f.to_call_before.0 == 0 {
                continue;
            }
            let Some(raised) = facts[..i].iter().rev().find(|g| g.increased_bet) else {
                continue;
            };
            // An all-in bettor has no answer left to give.
            let Some(user) = user(raised.player_id).filter(|_| raised.stack_after.0 > 0) else {
                continue;
            };
            let Some(answer) = direct.iter().find(|g| g.player_id == raised.player_id) else {
                continue;
            };
            let raise = f
                .amount
                .0
                .saturating_sub(f.to_call_before.0)
                .min(raised.stack_after.0);
            let pot = f.pot_before.0.saturating_add(f.to_call_before.0);
            let fold = f64::from(u8::from(answer.action == PlayerAction::Fold));
            crate::bot_adapt::observe_response(
                game(squid),
                beans,
                RAISE_FOLD_BASE + street_index,
                user,
                fold - raise_fold_prior(f64::from(raise), f64::from(pot)),
            );
            // Only a raise that left chips behind can be raised again.
            if f.stack_after.0 > 0 && raise < raised.stack_after.0 {
                let again = f64::from(u8::from(answer.increased_bet));
                crate::bot_adapt::observe_response(
                    game(squid),
                    beans,
                    RAISE_RERAISE_BASE + street_index,
                    user,
                    again - RERAISE_PRIOR,
                );
            }
        }
    }
}

/// The answer of the human whose preflop re-raise a bot raised again
/// (`raise`) for at most [`SIZED_FOUR_BET_STACK_SHARE`] of the shorter of
/// the two stacks (`before` = the street up to that raise, `direct` = the
/// actions after it up to the next raise): fold, call or raise again, and
/// the hand the human tabled when the pot it continued in was shown down.
fn observe_four_bet_answer(
    beans: bool,
    squid: bool,
    raise: &StreetActionFact,
    before: &[StreetActionFact],
    direct: &[StreetActionFact],
    humans: &[HumanResult],
) {
    let mut raises = before.iter().rev().filter(|g| g.increased_bet);
    let (Some(raised), Some(_)) = (raises.next(), raises.next()) else {
        return;
    };
    // An all-in re-raiser has no answer left to give.
    let Some(human) = humans
        .iter()
        .find(|h| h.player == raised.player_id)
        .filter(|_| raised.stack_after.0 > 0)
    else {
        return;
    };
    let total = |f: &StreetActionFact| f64::from(f.committed_to.0) + f64::from(f.stack_after.0);
    if f64::from(raise.committed_to.0)
        > SIZED_FOUR_BET_STACK_SHARE * total(raise).min(total(raised))
    {
        return;
    }
    let Some(answer) = direct.iter().find(|g| g.player_id == raised.player_id) else {
        return;
    };
    let fold = answer.action == PlayerAction::Fold;
    observe_four_bet(
        beans,
        squid,
        human.user,
        fold,
        answer.increased_bet,
        human.shown.filter(|_| !fold),
    );
}

/// Share of hands a blind gives up to a first-in open with nobody else in
/// the pot, as the bots' own defence of that spot plays it
/// ([`super::reference_facing_open_widths`]): `big_blind` or the small
/// blind, against the opener with `behind` players still to act (1 = the
/// small blind, 2 = the button, 3 = the cutoff). `None` for an earlier seat:
/// an open from there is not a steal.
pub fn steal_fold_prior(big_blind: bool, behind: usize) -> Option<f64> {
    use super::{FacingOpenSpot, HeroBucket, OpenerBucket};
    let opener = match behind {
        1 => OpenerBucket::SmallBlind,
        2 => OpenerBucket::Button,
        3 => OpenerBucket::Cutoff,
        _ => return None,
    };
    let hero = if big_blind {
        HeroBucket::BigBlind
    } else {
        HeroBucket::SmallBlind
    };
    let widths = super::reference_facing_open_widths(FacingOpenSpot { hero, opener });
    Some((1.0 - (widths.three_bet_pct + widths.call_pct) / 100.0).clamp(0.0, 1.0))
}

/// Share of its opens a player gives up to a sized 3-bet: about what the
/// charts' own opener folds to one.
pub const THREE_BET_FOLD_PRIOR: f64 = 0.50;

/// Share of its limps a player gives up to a raise over them.
pub const ISO_FOLD_PRIOR: f64 = 0.40;

/// The answers of humans to a bot's preflop raise that is not all-in
/// (`raise`; `before` = the street up to it, `direct` = the actions after it
/// up to the next raise):
///
/// * a first-in open from the cutoff, the button or the small blind: each
///   blind's fold or not, while everyone before it folded;
/// * a raise over limps: each limper's fold or not;
/// * a sized 3-bet: the opener's fold or not.
///
/// Each is recorded as its difference from the share the bots assume, so a
/// player who gives the blinds up, folds every open to a 3-bet or limps and
/// folds reads positive within about ten answers, and one who defends reads
/// negative ([`crate::bot_adapt::observe_response`]).
#[allow(clippy::too_many_arguments)]
fn observe_preflop_answers(
    beans: bool,
    squid: bool,
    (small_blind, big_blind): (u32, u32),
    dealt: usize,
    raise: &StreetActionFact,
    before: &[StreetActionFact],
    direct: &[StreetActionFact],
    humans: &[HumanResult],
) {
    if !raise.full_raise {
        return;
    }
    // A raise for most of a stack is answered as an all-in, not as a raise.
    let total = |f: &StreetActionFact| f64::from(f.committed_to.0) + f64::from(f.stack_after.0);
    let sized = |answer: &StreetActionFact| {
        let answerer = f64::from(raise.committed_to.0.saturating_sub(answer.to_call_before.0))
            + f64::from(answer.stack_before.0);
        f64::from(raise.committed_to.0) <= SIZED_FOUR_BET_STACK_SHARE * total(raise).min(answerer)
    };
    let user = |p: PlayerId| humans.iter().find(|h| h.player == p).map(|h| h.user);
    let observe = |line, user, fold: bool, prior: f64| {
        crate::bot_adapt::observe_response(
            game(squid),
            beans,
            line,
            user,
            f64::from(u8::from(fold)) - prior,
        );
    };
    let raises_before = before.iter().filter(|f| f.increased_bet).count();
    if raises_before == 1 {
        // A 3-bet: the opener's answer, unless it is priced as an all-in.
        let Some(opened) = before.iter().find(|f| f.increased_bet) else {
            return;
        };
        if !opened.full_raise || opened.stack_after.0 == 0 {
            return;
        }
        if let (Some(user), Some(answer)) = (
            user(opened.player_id),
            direct
                .iter()
                .find(|g| g.player_id == opened.player_id)
                .filter(|g| sized(g)),
        ) {
            observe(
                THREE_BET_FOLD,
                user,
                answer.action == PlayerAction::Fold,
                THREE_BET_FOLD_PRIOR,
            );
        }
        return;
    }
    if raises_before != 0 {
        return;
    }
    let limpers: Vec<PlayerId> = before
        .iter()
        .filter(|f| f.is_call_like())
        .map(|f| f.player_id)
        .collect();
    if !limpers.is_empty() {
        let mut seen = HashSet::new();
        for g in direct {
            if !limpers.contains(&g.player_id) || !seen.insert(g.player_id) || !sized(g) {
                continue;
            }
            if let Some(user) = user(g.player_id) {
                let large = f64::from(raise.committed_to.0)
                    > ISO_LARGE_BB * f64::from(big_blind.max(1));
                observe(
                    if large { ISO_FOLD_LARGE } else { ISO_FOLD },
                    user,
                    g.action == PlayerAction::Fold,
                    ISO_FOLD_PRIOR,
                );
            }
        }
        return;
    }
    if before.iter().any(|f| f.action != PlayerAction::Fold) {
        return;
    }
    // A first-in open: the blinds are the players who owe less than the
    // whole open by exactly their post. Answers end at the first player who
    // does not fold; a blind behind that one no longer answers the open alone.
    let behind = dealt.saturating_sub(1 + before.len());
    for g in direct {
        let posted = raise.committed_to.0.saturating_sub(g.to_call_before.0);
        let blind = if posted == big_blind && big_blind > 0 {
            Some(true)
        } else if posted == small_blind && small_blind > 0 && small_blind != big_blind {
            Some(false)
        } else {
            None
        };
        let fold = g.action == PlayerAction::Fold;
        if let (Some(big), Some(user)) = (blind.filter(|_| sized(g)), user(g.player_id)) {
            if let Some(prior) = steal_fold_prior(big, behind) {
                let line = if big { STEAL_FOLD_BB } else { STEAL_FOLD_SB };
                observe(line, user, fold, prior);
            }
        }
        if !fold {
            break;
        }
    }
}

/// A 4-bet for more of the shorter stack than this is priced as an all-in:
/// the share above which the charts jam instead of sizing a raise.
pub(crate) const SIZED_FOUR_BET_STACK_SHARE: f64 = 0.40;

/// One answer of `user` to a sized 4-bet by a bot. These answers are rare,
/// so the two frequency cells keep a memory of about thirty
/// ([`crate::bot_adapt::observe_result`]): five answers move a read by a
/// seventh of what they average, sixty by five sixths. A tabled hand comes
/// with one answer in three or four and says more than an answer does, so
/// its cell keeps the memory of ten of the other response cells.
pub(super) fn observe_four_bet(
    beans: bool,
    squid: bool,
    user: Uuid,
    fold: bool,
    again: bool,
    shown: Option<engine::HoleCards>,
) {
    let share = |hit: bool| f64::from(u8::from(hit));
    let observe = |line, excess| {
        crate::bot_adapt::observe_result(game(squid), beans, line, user, excess);
    };
    observe(FOUR_BET_FOLD, share(fold) - FOUR_BET_FOLD_PRIOR);
    observe(FOUR_BET_RERAISE, share(again) - FOUR_BET_RERAISE_PRIOR);
    if let Some(hole) = shown {
        crate::bot_adapt::observe_response(
            game(squid),
            beans,
            FOUR_BET_SHOWN,
            user,
            hand_place(hole) - FOUR_BET_SHOWN_PRIOR,
        );
    }
}

/// Each bot's postflop opening bets (the street's first wager, nothing to
/// call) that at least one human answered. Every responder folding and the
/// bot taking the pot counts for each human who folded; a human continuing
/// and winning the hand while the bot lost it counts against that human.
fn observe_openings(
    beans: bool,
    bot_squid: impl Fn(PlayerId) -> Option<bool>,
    big_blind: u32,
    streets: &[(Street, Vec<StreetActionFact>)],
    dealt: &[PlayerId],
    humans: &[HumanResult],
    bots: impl IntoIterator<Item = BotResult>,
) {
    let bb = f64::from(big_blind.max(1));
    let human = |p: PlayerId| humans.iter().find(|h| h.player == p);
    let folded: HashSet<PlayerId> = streets
        .iter()
        .flat_map(|(_, facts)| facts.iter())
        .filter(|f| f.action == PlayerAction::Fold)
        .map(|f| f.player_id)
        .collect();
    for b in bots {
        let Some(squid) = bot_squid(b.player) else {
            continue;
        };
        let risked = (i64::from(b.start) + i64::from(b.awarded) - b.end).max(0) as u64;
        if risked == 0 {
            continue;
        }
        let net = b.end as f64 - f64::from(b.start) - b.luck;
        let took_pot = b.awarded > 0 && dealt.iter().all(|p| *p == b.player || folded.contains(p));
        for (street, facts) in streets {
            let Some(line) = open_line(*street) else {
                continue;
            };
            let Some(index) = facts.iter().position(|f| f.increased_bet) else {
                continue;
            };
            if facts[index].player_id != b.player || facts[index].to_call_before.0 != 0 {
                continue;
            }
            let responses = direct_responses(&facts[index + 1..]);
            let all_folded = responses.iter().all(|f| f.action == PlayerAction::Fold);
            let outcome = if all_folded && took_pot {
                Outcome::Uncontested
            } else if net < 0.0 {
                Outcome::OpenLost
            } else {
                continue;
            };
            // The bot's bet took the token with the pot, as a human's does.
            let net = match outcome {
                Outcome::Uncontested if squid => net + b.token.max(0.0),
                _ => net,
            };
            let mut seen = HashSet::new();
            for f in responses {
                let continued = f.action != PlayerAction::Fold;
                if continued != matches!(outcome, Outcome::OpenLost) || !seen.insert(f.player_id) {
                    continue;
                }
                let Some(h) = human(f.player_id) else {
                    continue;
                };
                // Only a human who won the hand beat the bet: one who folded
                // later or lost it too (to another seat) did not.
                if continued
                    && (folded.contains(&h.player) || h.end as f64 - h.luck <= f64::from(h.start))
                {
                    continue;
                }
                let user = h.user;
                crate::bot_adapt::observe(Observation {
                    game: game(squid),
                    beans,
                    line,
                    user,
                    risked: risked as f64 / bb,
                    net: net / bb,
                    outcome,
                });
            }
        }
    }
}

/// Widest range (share of combos) a fully positive pressure assumes for the
/// line's aggressor; never narrows a range already wider than this.
const WIDE_RANGE: f64 = 0.60;
/// Share of the assumed range a fully negative pressure removes.
const NARROW_SHARE: f64 = 0.50;
/// Relative swing of a postflop defence share (or fold frequency) at |s| = 1.
const DEFENCE_SWING: f64 = 0.35;
/// Most the preflop price floor's required-equity cap rises at s = 1.
const FLOOR_CAP_SWING: f64 = 0.10;
/// Shift of a modelled river equity at |s| = 1.
const EQUITY_SWING: f64 = 0.06;

/// Aggressor range width under pressure `s`.
pub(super) fn range_width(width: f64, s: f64) -> f64 {
    if s > 0.0 {
        width + s * (WIDE_RANGE - width).max(0.0)
    } else {
        width * (1.0 + NARROW_SHARE * s)
    }
}

/// Defence share under pressure `s` (the caller clamps it as before).
pub(super) fn defence_share(defend: f64, s: f64) -> f64 {
    defend * (1.0 + DEFENCE_SWING * s)
}

/// A fold frequency in percent under pressure `s`.
pub(super) fn fold_pct(pct: u8, s: f64) -> u8 {
    (f64::from(pct) * (1.0 - DEFENCE_SWING * s))
        .round()
        .clamp(0.0, 100.0) as u8
}

/// The preflop price floor's required-equity cap under pressure `s`.
pub(super) fn floor_cap(cap: f64, s: f64) -> f64 {
    cap + FLOOR_CAP_SWING * s.max(0.0)
}

/// The Shark's river minimum-defence floor under pressure `s`. The floor only
/// insures against bluffs the range model cannot see, so a line the bots kept
/// calling and losing to (s < 0) removes it in proportion, to nothing at
/// s = −1. A line that keeps
/// taking pots uncalled widens it like any defence share.
pub(super) fn river_floor(share: f64, s: f64) -> f64 {
    let floor = if s < 0.0 {
        share * (1.0 + s)
    } else {
        defence_share(share, s)
    };
    floor.clamp(0.0, 1.0)
}

/// Domain separation for the restraint fork of the bot RNG.
const RESTRAIN_FORK: u64 = 0x4f50_454e_5245_5354;

/// Check instead of opening a postflop bet without top pair or better, with
/// probability `-s` under a negative opening pressure: the humans left in the
/// pot have been answering such bets and winning. Bets with a made hand, and
/// every decision at `s >= 0`, are unchanged. The coin comes from a fork of
/// the bot RNG, so the action RNG is never advanced.
pub(super) fn restrain_open(ctx: &DecisionContext<'_>, action: PlayerAction) -> PlayerAction {
    let s = ctx.open_pressure;
    if !s.is_finite()
        || s >= 0.0
        || ctx.street == Street::Preflop
        || ctx.to_call.0 != 0
        || ctx.current_bet.0 != 0
        || !matches!(action, PlayerAction::Raise { .. } | PlayerAction::AllIn)
        || engine::solver::classify(ctx.hole, ctx.board)
            >= engine::solver::HandStrength::PairTopWeakKicker
    {
        return action;
    }
    let mut fork = StdRng::seed_from_u64(
        ctx.rng.clone().next_u64() ^ RESTRAIN_FORK ^ (ctx.street as u64) << 56,
    );
    if fork.gen::<f64>() < -s {
        PlayerAction::Check
    } else {
        action
    }
}

/// An opponent's modelled fold share to a bot opening bet under the opening
/// pressure `s`: toward none as answered bets keep losing, toward
/// [`OPEN_FOLD_CAP`] as they keep taking pots.
pub(crate) fn open_fold(fold: f64, s: f64) -> f64 {
    if s < 0.0 {
        fold * (1.0 + s)
    } else {
        fold + s * (OPEN_FOLD_CAP - fold).max(0.0)
    }
}

/// Highest fold share a fully positive opening pressure assumes.
const OPEN_FOLD_CAP: f64 = 0.75;

/// A modelled equity under pressure `s`.
pub(super) fn equity(equity: f64, s: f64) -> f64 {
    equity + EQUITY_SWING * s
}

/// Share of the way a river equity modelled against a bettor's line moves
/// toward its equity against the whole range that reached the river, under a
/// positive pressure `s` on that line: `RIVER_BLUFF_MIX × s`, none at `s <= 0`.
///
/// Each bet on the way narrows the modelled range to strong hands, so after
/// three streets of bets a two pair priced at 4% equity even when the read
/// said this line keeps taking pots uncalled: [`equity`] moves it by at most
/// [`EQUITY_SWING`], too little to ever call (prod 2026-12-05, 3-seat blood
/// squid, maxed river reads). Mixing toward the reached range lets the read
/// undo the narrowing it contradicts; replayed on his 873 bot decisions,
/// 0.5 recovered the most river value (0.75 and 1.0 slightly less).
pub(super) fn river_bluff_mix(s: f64) -> f64 {
    if s.is_finite() && s > 0.0 {
        RIVER_BLUFF_MIX * s.min(1.0)
    } else {
        0.0
    }
}

/// Largest [`river_bluff_mix`], at `s = 1`.
const RIVER_BLUFF_MIX: f64 = 0.5;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::BotPersona;

    #[test]
    fn personal_opening_read_recognizes_the_tables_half_pot_grid() {
        use engine::Chips;
        let classify = |street, pot, amount, price, sb, shove, deep| {
            let fact = StreetActionFact {
                player_id: PlayerId(1),
                action: PlayerAction::Raise {
                    amount: Chips(amount),
                },
                amount: Chips(amount),
                committed_to: Chips(amount),
                stack_before: Chips(43963),
                stack_after: Chips(43963 - amount),
                to_call_before: Chips(price),
                pot_before: Chips(pot),
                increased_bet: true,
                full_raise: true,
            };
            line(street, &[fact], 0, (sb, 100), shove, deep)
        };
        assert_eq!(
            classify(Street::River, 30456, 15250, 0, 50, false, false),
            Some(12)
        );
        assert_eq!(
            classify(Street::Flop, 6350, 3200, 0, 50, false, false),
            Some(6)
        );
        assert_eq!(
            classify(Street::Turn, 8750, 4400, 0, 50, false, true),
            Some(49)
        );
        assert_eq!(
            classify(Street::River, 30456, 15251, 0, 50, false, false),
            Some(13)
        );
        assert_eq!(
            classify(Street::River, 30456, 15250, 0, 10, false, false),
            Some(13)
        );
        assert_eq!(
            classify(Street::River, 30456, 15250, 0, 50, true, false),
            Some(14)
        );
        assert_eq!(
            classify(Street::River, 30356, 15350, 100, 50, false, false),
            Some(22)
        );
    }

    #[test]
    fn rounded_flop_open_uses_the_bettors_half_pot_history() {
        use crate::bot_adapt::{import, Saved};
        use engine::Chips;
        // Observed 50/100 squid table. Reuse the saved size and big-bet
        // reads with a fresh test owner, at their snapshot time.
        let owner = Uuid::new_v4();
        let saved = [(6, 0.2249), (7, 0.5427), (31, 0.2521)].map(|(line, pressure)| Saved {
            game: Game::HoldemSquid as u8,
            beans: true,
            line,
            pressure,
        });
        assert!(import(Some(owner), &saved, std::time::Duration::ZERO));
        let pressure = |user, amount| {
            let fact = StreetActionFact {
                player_id: PlayerId(1),
                action: PlayerAction::Raise {
                    amount: Chips(amount),
                },
                amount: Chips(amount),
                committed_to: Chips(amount),
                stack_before: Chips(20000),
                stack_after: Chips(20000 - amount),
                to_call_before: Chips::ZERO,
                pot_before: Chips(6350),
                increased_bet: true,
                full_raise: true,
            };
            facing_pressure(
                |line, user| player_pressure(BotPersona::Shark, true, true, line, user),
                Street::Flop,
                &[fact],
                (50, 100),
                amount,
                false,
                |_| {
                    Some(Bettor {
                        user: Some(user),
                        ..Default::default()
                    })
                },
            )
        };
        assert_eq!(pressure(owner, 3200), pressure(owner, 3175));
        assert_eq!(pressure(owner, 3200), 0.0);
        assert!((pressure(owner, 3250) - 0.2427).abs() < 0.0001);
        assert_eq!(pressure(Uuid::new_v4(), 3250), 0.0);
    }

    #[test]
    fn mushroom_river_steals_train_only_this_small_blinds_defence() {
        use engine::Chips;
        let bettor = PlayerId(1);
        let bot = PlayerId(2);
        let user = Uuid::new_v4();
        // Three actual 50/100 river pots. Poker winnings exclude the 6,000
        // in other players' mushrooms. Use no squid bonus in this scenario.
        for (pot, bet, invested) in [
            (10800, 7200, 12050),
            (9350, 6250, 10050),
            (30456, 15250, 30128),
        ] {
            let wager = StreetActionFact {
                player_id: bettor,
                action: PlayerAction::Raise { amount: Chips(bet) },
                amount: Chips(bet),
                committed_to: Chips(bet),
                stack_before: Chips(50000),
                stack_after: Chips(50000 - bet),
                to_call_before: Chips::ZERO,
                pot_before: Chips(pot),
                increased_bet: true,
                full_raise: true,
            };
            let fold = StreetActionFact {
                player_id: bot,
                action: PlayerAction::Fold,
                amount: Chips::ZERO,
                committed_to: Chips::ZERO,
                stack_before: Chips(40000),
                stack_after: Chips(40000),
                to_call_before: Chips(bet),
                pot_before: Chips(pot + bet),
                increased_bet: false,
                full_raise: false,
            };
            observe_hand(
                true,
                (50, 100),
                &[(Street::River, vec![wager, fold])],
                &[bettor, bot],
                |p| (p == bot).then_some(false),
                [HumanResult {
                    player: bettor,
                    user,
                    start: 60000,
                    end: i64::from(60000 + pot + bet - invested),
                    awarded: pot + bet,
                    luck: 0.0,
                    token: 0.0,
                    mushroom_prize: 6000,
                    bluff: false,
                    shown: None,
                }],
                [],
            );
        }
        let big = |owner, sb| {
            player_pressure(
                BotPersona::Shark,
                true,
                false,
                wager_line(33, sb),
                Some(owner),
            )
        };
        assert!(big(user, true) > 0.10);
        assert_eq!(big(user, false), 0.0);
        assert_eq!(big(Uuid::new_v4(), true), 0.0);
    }

    #[test]
    fn overpot_folds_train_only_the_responding_seats_context() {
        let player = PlayerId(1);
        let other = PlayerId(2);
        let responder = PlayerId(3);
        let user = Uuid::new_v4();
        let stranger = Uuid::new_v4();
        let bet = StreetActionFact {
            player_id: player,
            action: PlayerAction::Raise {
                amount: engine::Chips(120),
            },
            amount: engine::Chips(120),
            committed_to: engine::Chips(120),
            stack_before: engine::Chips(300),
            stack_after: engine::Chips(180),
            to_call_before: engine::Chips::ZERO,
            pot_before: engine::Chips(100),
            increased_bet: true,
            full_raise: true,
        };
        let fold = StreetActionFact {
            player_id: responder,
            action: PlayerAction::Fold,
            amount: engine::Chips::ZERO,
            committed_to: engine::Chips::ZERO,
            stack_before: engine::Chips(300),
            stack_after: engine::Chips(300),
            to_call_before: bet.amount,
            pot_before: engine::Chips(220),
            increased_bet: false,
            full_raise: false,
        };
        let streets = [
            (
                Street::Turn,
                vec![StreetActionFact {
                    player_id: other,
                    ..fold.clone()
                }],
            ),
            (Street::River, vec![bet.clone(), fold]),
        ];
        for _ in 0..12 {
            observe_hand(
                true,
                (5, 10),
                &streets,
                &[player, other, responder],
                |id| {
                    if id == responder {
                        Some(false)
                    } else if id == other {
                        Some(true)
                    } else {
                        None
                    }
                },
                [HumanResult {
                    player,
                    user,
                    start: 350,
                    end: 400,
                    awarded: 220,
                    luck: 0.0,
                    token: 80.0,
                    mushroom_prize: 0,
                    bluff: false,
                    shown: None,
                }],
                [],
            );
        }
        let read = |user, squid| {
            facing_pressure(
                |line, id| player_pressure(BotPersona::Shark, true, squid, line, id),
                Street::River,
                std::slice::from_ref(&bet),
                (5, 10),
                120,
                false,
                |_| {
                    Some(Bettor {
                        user: Some(user),
                        ..Default::default()
                    })
                },
            )
        };
        assert!(read(user, false) > 0.0);
        assert_eq!(read(user, true), 0.0);
        assert_eq!(read(stranger, false), 0.0);
    }

    #[test]
    fn preflop_shove_results_follow_the_players_raise_depth() {
        use engine::Chips;
        let user = Uuid::new_v4();
        let other_user = Uuid::new_v4();
        let bettor = PlayerId(1);
        let opener = PlayerId(3);
        let blind = PlayerId(2);
        let raise = StreetActionFact {
            player_id: opener,
            action: PlayerAction::Raise {
                amount: Chips(6600),
            },
            amount: Chips(6600),
            committed_to: Chips(6600),
            stack_before: Chips(225000),
            stack_after: Chips(218400),
            to_call_before: Chips(3000),
            pot_before: Chips(4500),
            increased_bet: true,
            full_raise: true,
        };
        let shove = StreetActionFact {
            player_id: bettor,
            action: PlayerAction::AllIn,
            amount: Chips(379500),
            committed_to: Chips(381000),
            stack_before: Chips(379500),
            stack_after: Chips::ZERO,
            to_call_before: Chips(5100),
            pot_before: Chips(11100),
            increased_bet: true,
            full_raise: true,
        };
        let fold = StreetActionFact {
            player_id: opener,
            action: PlayerAction::Fold,
            amount: Chips::ZERO,
            committed_to: Chips(6600),
            stack_before: Chips(218400),
            stack_after: Chips(218400),
            to_call_before: Chips(374400),
            pot_before: Chips(390600),
            increased_bet: false,
            full_raise: false,
        };
        let blind_fold = StreetActionFact {
            player_id: blind,
            committed_to: Chips(3000),
            stack_before: Chips(291000),
            stack_after: Chips(291000),
            to_call_before: Chips(378000),
            ..fold.clone()
        };
        let streets = [(
            Street::Preflop,
            vec![raise.clone(), shove.clone(), blind_fold, fold],
        )];
        for _ in 0..12 {
            observe_hand(
                true,
                (1500, 3000),
                &streets,
                &[bettor, blind, opener],
                |p| (p != bettor).then_some(true),
                [HumanResult {
                    player: bettor,
                    user,
                    start: 381000,
                    end: 390600,
                    awarded: 390600,
                    luck: 0.0,
                    token: 120000.0,
                    mushroom_prize: 0,
                    bluff: false,
                    shown: None,
                }],
                [],
            );
        }
        let read = |facts: &[StreetActionFact], owner| {
            facing_pressure(
                |line, id| player_pressure(BotPersona::Shark, true, true, line, id),
                Street::Preflop,
                facts,
                (1500, 3000),
                218400,
                false,
                |_| {
                    Some(Bettor {
                        user: Some(owner),
                        ..Default::default()
                    })
                },
            )
        };
        let reraised = [raise.clone(), shove.clone()];
        let pressure = read(&reraised, user);
        assert!(range_width(0.12, pressure) > 0.12);
        assert_eq!(read(&reraised, other_user), 0.0);
        assert_eq!(read(std::slice::from_ref(&shove), user), 0.0);
        assert_eq!(read(&[raise.clone(), raise, shove], user), 0.0);
    }

    #[test]
    fn delayed_multiway_overbets_learn_once_per_hand_even_for_the_last_responder() {
        use engine::{Chips, GameHand, PokerRng};
        use PlayerAction::{Call, Check, Fold, Raise};
        let user = Uuid::new_v4();
        let seats = [PlayerId(1), PlayerId(2), PlayerId(3)];
        let play = |delayed: bool| {
            let mut game = GameHand::new_with_rng(
                seats
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| (p, Chips(2000), i as u8))
                    .collect(),
                0,
                Chips(10),
                Chips(5),
                PokerRng::from_seed_bytes([12; 32]),
            );
            game.start().unwrap();
            let mut act = |a| {
                game.apply_action(game.current_actor().unwrap(), a).unwrap();
            };
            for a in [Call, Call, Check, Check, Check] {
                act(a);
            }
            if delayed {
                act(Check);
            } else {
                act(Raise { amount: Chips(20) });
                act(Call);
                act(Call);
            }
            for a in [
                Check,
                Check,
                Raise {
                    amount: Chips(if delayed { 40 } else { 20 }),
                },
                Call,
                Call,
                Check,
                Check,
                Raise { amount: Chips(225) },
                Fold,
                if delayed { Fold } else { Call },
            ] {
                act(a);
            }
            [Street::Preflop, Street::Flop, Street::Turn, Street::River]
                .map(|s| (s, game.street_action_facts(s)))
        };
        let delayed = play(true);
        let triple = play(false);
        let facts = &delayed[3].1;
        assert_eq!(facts[2].pot_before, Chips(150));
        assert_eq!(facts[..4], triple[3].1[..4]);
        let record = |steal: bool| {
            observe_hand(
                true,
                (5, 10),
                if steal { &delayed } else { &triple },
                &seats,
                |p| (p != seats[0]).then_some(true),
                [HumanResult {
                    player: seats[0],
                    user,
                    start: 2000,
                    end: if steal { 2100 } else { 2325 },
                    awarded: if steal { 375 } else { 600 },
                    luck: 0.,
                    token: 100.,
                    mushroom_prize: 0,
                    bluff: false,
                    shown: None,
                }],
                [],
            )
        };
        let read = |owner, last: bool, flop_checked, initiative| {
            facing_pressure(
                |line, id| player_pressure(BotPersona::Shark, true, true, line, id),
                Street::River,
                &facts[..if last { 4 } else { 3 }],
                (5, 10),
                225,
                false,
                |_| {
                    Some(Bettor {
                        user: Some(owner),
                        mushroom_sb: false,
                        spot: Some(WagerSpot {
                            heads_up: last,
                            initiative,
                            flop_checked,
                        }),
                    })
                },
            )
        };
        record(true);
        assert_eq!(read(user, true, true, true), 0.);
        for _ in 0..12 {
            record(false);
            record(true);
        }
        let late = read(user, true, true, true);
        assert!(late > 0.);
        assert!((late - read(user, false, true, true)).abs() < 1e-6);
        assert!(read(user, true, false, true) < 0.);
        assert!(late > read(user, true, true, false));
        assert_eq!(read(Uuid::new_v4(), true, true, true), 0.);
    }

    #[test]
    fn same_river_size_learns_opposite_results_after_a_barrel_and_a_check_through() {
        use engine::{Chips, GameHand, PokerRng};
        let user = Uuid::new_v4();
        let (bettor, bot) = (PlayerId(1), PlayerId(2));
        // Same 400 pot and 200 bet. In one line the bettor built the pot
        // on the turn. In the other both players checked the turn.
        let play = |barrel: bool| {
            let mut game = GameHand::new_with_rng(
                vec![(bettor, Chips(2000), 0), (bot, Chips(2000), 1)],
                0,
                Chips(10),
                Chips(5),
                PokerRng::from_seed_bytes([37; 32]),
            );
            game.start().unwrap();
            let check = PlayerAction::Check;
            let raise = |n| PlayerAction::Raise { amount: Chips(n) };
            for action in [
                raise(if barrel { 100 } else { 200 }),
                PlayerAction::Call,
                check.clone(),
                check.clone(),
                check.clone(),
                if barrel { raise(100) } else { check.clone() },
            ] {
                game.apply_action(game.current_actor().unwrap(), action)
                    .unwrap();
            }
            if barrel {
                game.apply_action(bot, PlayerAction::Call).unwrap();
            }
            game.apply_action(bot, check).unwrap();
            game.apply_action(bettor, raise(200)).unwrap();
            game.apply_action(
                bot,
                if barrel {
                    PlayerAction::Fold
                } else {
                    PlayerAction::Call
                },
            )
            .unwrap();
            [Street::Preflop, Street::Flop, Street::Turn, Street::River]
                .map(|s| (s, game.street_action_facts(s)))
        };
        let barrel = play(true);
        let probe = play(false);
        let facts = &barrel[3].1[..2];
        assert_eq!(facts, &probe[3].1[..2]);
        assert_eq!(facts[1].pot_before, Chips(400));
        let settle = |streets: &[(Street, Vec<StreetActionFact>)], won| {
            observe_hand(
                true,
                (5, 10),
                streets,
                &[bettor, bot],
                |p| (p == bot).then_some(false),
                [HumanResult {
                    player: bettor,
                    user,
                    start: 2000,
                    end: 1600 + i64::from(won),
                    awarded: won,
                    luck: 0.,
                    token: 0.,
                    mushroom_prize: 0,
                    bluff: false,
                    shown: None,
                }],
                [],
            );
        };
        let read = |id, init: Option<bool>, price, mushroom, deep| {
            facing_pressure(
                |line, owner| player_pressure(BotPersona::Shark, true, false, line, owner),
                Street::River,
                facts,
                (5, 10),
                price,
                deep,
                |_| {
                    Some(Bettor {
                        user: Some(id),
                        spot: init.map(|initiative| WagerSpot {
                            heads_up: true,
                            initiative,
                            flop_checked: false,
                        }),
                        mushroom_sb: mushroom,
                    })
                },
            )
        };
        settle(&barrel, 600);
        assert_eq!(read(user, Some(true), 200, false, false), 0.);
        for _ in 0..12 {
            settle(&probe, 800);
            settle(&barrel, 600);
        }
        let broad = read(user, None, 200, false, false);
        assert!(read(user, Some(true), 200, false, false) > 0.);
        assert!(read(user, Some(false), 200, false, false) < broad);
        assert!(read(user, Some(false), 200, false, false) < 0.);
        assert_eq!(read(Uuid::new_v4(), Some(true), 200, false, false), 0.);
        assert_eq!(read(user, Some(true), 200, false, true), 0.);
        for (call, mushroom) in [(199, false), (200, true)] {
            assert!(
                (read(user, Some(true), call, mushroom, false)
                    - read(user, None, call, mushroom, false))
                .abs()
                    < 1e-6
            );
        }
    }

    #[test]
    fn a_later_cold_call_answers_the_raise_not_the_open() {
        use engine::{Chips, GameHand, PokerRng};
        let mut game = GameHand::new_with_rng(
            (0..3)
                .map(|s| (PlayerId(u64::from(s)), Chips(1000), s))
                .collect(),
            0,
            Chips(10),
            Chips(5),
            PokerRng::from_seed_bytes([29; 32]),
        );
        game.start().unwrap();
        for action in [
            PlayerAction::Call,
            PlayerAction::Call,
            PlayerAction::Check,
            PlayerAction::Raise { amount: Chips(20) },
            PlayerAction::Raise { amount: Chips(60) },
            PlayerAction::Call,
            PlayerAction::Fold,
        ] {
            game.apply_action(game.current_actor().unwrap(), action)
                .unwrap();
        }
        let facts = game.street_action_facts(Street::Flop);
        assert_eq!(direct_responses(&facts[1..]), &facts[1..2]);
        assert_eq!(direct_responses(&facts[2..]), &facts[2..]);
    }

    #[test]
    fn repeated_river_shoves_adapt_only_the_players_matched_size() {
        let user = Uuid::new_v4();
        let stranger = Uuid::new_v4();
        let make = |amount| StreetActionFact {
            player_id: PlayerId(1),
            action: PlayerAction::AllIn,
            amount: engine::Chips(amount),
            committed_to: engine::Chips(amount),
            stack_before: engine::Chips(amount),
            stack_after: engine::Chips::ZERO,
            to_call_before: engine::Chips::ZERO,
            pot_before: engine::Chips(100),
            increased_bet: true,
            full_raise: true,
        };
        let large = make(250);
        let small = make(80);
        let pressure = |fact, call, person, four_bet| {
            facing_pressure(
                |line, user| player_pressure(BotPersona::Shark, true, false, line, user),
                Street::River,
                &[fact],
                (5, 10),
                call,
                four_bet,
                |_| {
                    Some(Bettor {
                        user: Some(person),
                        ..Default::default()
                    })
                },
            )
        };
        let settle = |person, call| {
            let call_fact = StreetActionFact {
                player_id: PlayerId(2),
                action: PlayerAction::Call,
                amount: engine::Chips(call),
                committed_to: engine::Chips(call),
                stack_before: engine::Chips(call),
                stack_after: engine::Chips::ZERO,
                to_call_before: large.amount,
                pot_before: engine::Chips(350),
                increased_bet: false,
                full_raise: false,
            };
            observe_hand(
                true,
                (5, 10),
                &[(Street::River, vec![large.clone(), call_fact])],
                &[PlayerId(1), PlayerId(2), PlayerId(3)],
                |id| match id.inner() {
                    2 => Some(false),
                    3 => Some(true),
                    _ => None,
                },
                [HumanResult {
                    player: PlayerId(1),
                    user: person,
                    start: 300,
                    end: i64::from(350 + call),
                    awarded: 100 + 2 * call,
                    luck: 0.0,
                    token: 0.0,
                    mushroom_prize: 0,
                    bluff: false,
                    shown: None,
                }],
                [BotResult {
                    player: PlayerId(2),
                    start: 50 + call,
                    end: 0,
                    awarded: 0,
                    luck: 0.0,
                    token: 0.0,
                }],
            );
        };
        settle(user, 250);
        assert_eq!(pressure(large.clone(), 250, user, false), 0.0);
        for _ in 0..12 {
            settle(user, 250);
        }
        assert!(pressure(large.clone(), 250, user, false) < 0.0);
        for line in [14, 33] {
            assert_eq!(
                player_pressure(BotPersona::Shark, true, false, line, Some(user)),
                0.0
            );
        }
        assert_eq!(pressure(large.clone(), 80, user, false), 0.0);
        assert_eq!(pressure(large.clone(), 250, user, true), 0.0);
        assert_eq!(pressure(large.clone(), 250, stranger, false), 0.0);
        // A second bot still contesting a squid token never answered this wager.
        assert_eq!(
            player_pressure(
                BotPersona::Shark,
                true,
                true,
                river_shove_line(&large, 250, false),
                Some(user)
            ),
            0.0
        );
        let short_stack_opponent = Uuid::new_v4();
        for _ in 0..13 {
            settle(short_stack_opponent, 80);
        }
        assert_eq!(
            pressure(large.clone(), 250, short_stack_opponent, false),
            0.0
        );
        let capped = pressure(large, 80, short_stack_opponent, false);
        assert!(capped < 0.0);
        let near_pot = pressure(small, 80, short_stack_opponent, false);
        assert!((capped - near_pot).abs() < 1e-6);
    }

    #[test]
    fn shark_pressure_follows_only_repeated_results_for_this_player_and_line() {
        let known = Uuid::new_v4();
        let stranger = Uuid::new_v4();
        let beans = true;
        let street = Street::River;
        let line = open_line(street).unwrap();
        let won_open = Observation {
            game: Game::Holdem,
            beans,
            line,
            user: known,
            risked: 1.0,
            net: 2.0,
            outcome: Outcome::Uncontested,
        };
        let personal = |line, user| player_pressure(BotPersona::Shark, beans, false, line, user);
        let open = |player| opening_pressure(personal, street, player);

        crate::bot_adapt::observe(won_open);
        assert_eq!(open(Some(known)), 0.0);
        for _ in 0..8 {
            crate::bot_adapt::observe(won_open);
        }
        assert!(open(Some(known)) > 0.5);
        assert_eq!(open(Some(stranger)), 0.0);
        assert_eq!(open(None), 0.0);
        assert_eq!(opening_pressure(personal, Street::Turn, Some(known)), 0.0);
        assert_eq!(
            player_pressure(BotPersona::Shark, false, false, line, Some(known)),
            0.0
        );
        assert!(player_pressure(BotPersona::Tag, beans, false, line, Some(stranger)) > 0.05);

        for _ in 0..10 {
            crate::bot_adapt::observe(Observation {
                net: -2.0,
                outcome: Outcome::OpenLost,
                ..won_open
            });
        }
        let known_pressure = open(Some(known));
        assert!(known_pressure < -0.5);
        let mut responder = crate::bot::SquidRead::prior(0);
        responder.open_pressure = known_pressure;
        let unknown = crate::bot::SquidRead::prior(1);
        assert!(responder.fold_to_open(2, BotPersona::Shark, known_pressure) < 0.2);
        assert_eq!(
            unknown.fold_to_open(2, BotPersona::Shark, known_pressure),
            unknown.folds[2]
        );
        assert!(unknown.fold_to_open(2, BotPersona::Tag, known_pressure) < 0.2);
        assert_eq!(open(Some(stranger)), 0.0);
    }
}
