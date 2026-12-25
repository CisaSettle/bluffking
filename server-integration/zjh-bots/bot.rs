//! 炸金花 bot: blind play until it looks, then equity-driven decisions from
//! its own three cards and public betting signals only.
//!
//! Equity against one live opponent is the share of the 18 424 three-card
//! hands they could hold (deck minus our cards) that we beat under
//! [`rules::compare`], so the 235-beats-豹子 rule is included and a tie counts
//! as a loss (the initiator loses a tied compare). Public signals narrow an
//! opponent's range: a seat that raised after looking is assumed to hold a
//! hand in the upper part of the ranking plus a share of bluffs, a looked
//! caller drops more of the bottom with every call, a blind seat is uniform
//! (the credits are measured from real hands, see [`HUMAN_RAISE`]). Several opponents are combined as the product of
//! the pairwise equities — a heuristic, not an exact multiway EV. Heads-up
//! without a value hand, a looked bot raises when the fold equity of a raise
//! beats its base action ([`raise_plan`]): the opponent folds the part of its
//! range that cannot call the range the raise represents at its price, bent by
//! the bots' online read of raising into that player, so bluffs stop against a
//! player who keeps calling them down. A human's looked raise is credited
//! the same at every size, scaled by how often that player raises after
//! looking ([`share_floor`]) and bent by the bots' read of the line; a looked
//! caller by how many times it has paid and how seldom that player keeps a
//! looked hand. A blind bot looks when looking is worth more than calling
//! blind ([`blind_values`]). The RNG only mixes style-specific
//! decisions. Every bot plays the same strategy and draws a bolder or
//! steadier mood once per hand. Every action returned comes from
//! [`Hand::legal`].
//!
//! 五选三: a bot keeps its best three as soon as it looks; opponents are
//! priced from the sampled best-three-of-five distribution, without card
//! removal or the public discards.

use std::sync::OnceLock;

use rand::Rng;

use super::hand::{Action, Hand, Legal, LogEntry, RAISE_MULTS};
use super::rules::{self, Card, HandValue, Wild};

/// Public room context only: no opponent cards or deck information.
pub struct Context<'a> {
    pub room_code: &'a str,
    pub hand_id: uuid::Uuid,
    /// Seats held by humans and their accounts, for blind-human courtesy and
    /// the online counter-exploitation reads ([`crate::bot_adapt`]).
    pub humans: &'a [(usize, uuid::Uuid)],
    /// Gold-bean table: bean and no-stakes reads never mix.
    pub beans: bool,
}

impl Context<'_> {
    fn human(&self, seat: usize) -> Option<uuid::Uuid> {
        self.humans
            .iter()
            .find(|(s, _)| *s == seat)
            .map(|(_, u)| *u)
    }
}

/// The public line a seat shows the bots for [`crate::bot_adapt`]: its
/// largest raise so far, bucketed by the raised-to level in antes (≤2, ≤5,
/// ≤10, ≤50, above), plus 5 when it had already looked at that raise, plus
/// [`CROWD_LINE`] when the seat's raises went into [`CROWD`] or more live
/// opponents ([`Raises::live`]). `None` until the seat raises.
pub fn line(hand: &Hand, seat: usize) -> Option<u8> {
    raise_line(&Raises::of(hand, seat), hand.cfg.ante.max(1))
}

fn raise_line(raises: &Raises, ante: u64) -> Option<u8> {
    let mut best: Option<(u8, bool)> = None;
    for &(level, looked) in &raises.all {
        let bucket = match level / ante {
            0..=2 => 0,
            3..=5 => 1,
            6..=10 => 2,
            11..=50 => 3,
            _ => 4,
        };
        best = best.max(Some((bucket, looked)));
    }
    let crowd = raises.live? >= CROWD;
    best.map(|(bucket, looked)| bucket + 5 * u8::from(looked) + if crowd { CROWD_LINE } else { 0 })
}

/// A seat's raises this hand, from the public log.
struct Raises {
    /// `(level, looked)` of each raise, in order.
    all: Vec<(u64, bool)>,
    /// Live opponents when the seat looked at its cards, or at its first
    /// raise when it has not looked: the one table context its line,
    /// raise-rate read and credit all use. Fixed before the seat sees its
    /// hand, so a player cannot steer strong hands into another context by
    /// waiting for the table to thin.
    live: Option<usize>,
    /// The seat called, compared or raised after looking: it has kept the
    /// hand it saw. A bare look, even out of turn at the deal, keeps nothing.
    kept: bool,
}

impl Raises {
    fn of(hand: &Hand, seat: usize) -> Self {
        let mut looked = false;
        let mut out: Vec<usize> = Vec::new();
        let mut all = Vec::new();
        let (mut at_look, mut at_raise) = (None, None);
        let mut kept = false;
        for entry in &hand.log {
            match entry {
                LogEntry::Call { seat: s, .. } | LogEntry::Compare { seat: s, .. }
                    if *s == seat && looked =>
                {
                    kept = true;
                }
                LogEntry::Look { seat: s } if *s == seat => {
                    looked = true;
                    at_look = Some(live_opponents(hand, seat, &out));
                }
                LogEntry::Raise { seat: s, level, .. } if *s == seat => {
                    at_raise.get_or_insert_with(|| live_opponents(hand, seat, &out));
                    all.push((*level, looked));
                    kept |= looked;
                }
                _ => {}
            }
            if let Some(gone) = left(entry) {
                out.push(gone);
            }
        }
        Self {
            all,
            live: at_look.or(at_raise),
            kept,
        }
    }

    /// The largest raise made after looking.
    fn top_looked(&self) -> Option<u64> {
        self.all.iter().filter(|r| r.1).map(|r| r.0).max()
    }
}

/// The seat an entry takes out of the hand: a fold, or a compare's loser
/// (a compare loser has no fold entry of its own).
fn left(entry: &LogEntry) -> Option<usize> {
    match entry {
        LogEntry::Fold { seat, .. } => Some(*seat),
        LogEntry::Compare {
            seat,
            target,
            winner,
            ..
        } => Some(if winner == seat { *target } else { *seat }),
        _ => None,
    }
}

/// Seats other than `seat` still live once the seats in `out` have left.
fn live_opponents(hand: &Hand, seat: usize, out: &[usize]) -> usize {
    hand.players
        .iter()
        .filter(|p| p.seat != seat && !out.contains(&p.seat))
        .count()
}

/// Live opponents from which a raise counts as made into a crowd: a
/// player's raises at a full table say little about the same player's
/// raises four-handed (hosted tables, 11-20..24: one player raised at 65% of his
/// first looked decisions heads-up and 44% against more players at four
/// seats, but 7% at ten seats, and his read from the small tables, where his
/// raises kept taking pots, made the bots pay off the full-table raises).
const CROWD: usize = 4;
/// Offset of the crowd lines: 14..=23 mirror [`line`]'s 0..=9.
const CROWD_LINE: u8 = 14;

/// [`crate::bot_adapt`] rate lines 11..=13: how often a human who looked
/// raises at some point after looking, by the live opponents when it looked
/// ([`Raises::live`]): one, two or three, and [`CROWD`] or more. The rate cell
/// ([`crate::bot_adapt::observe_rate`]) reads the excess over one raise in
/// [`RAISE_RATE_PER`] looked hands, in units of that baseline.
const RAISE_RATE_LINE: u8 = 11;
const RAISE_RATE_PER: usize = 3;

fn raise_rate_line(live_opponents: usize) -> u8 {
    RAISE_RATE_LINE
        + match live_opponents {
            0 | 1 => 0,
            2..CROWD => 1,
            _ => 2,
        }
}

/// [`crate::bot_adapt`] rate lines 24..=26: how often a human who looked
/// does not fold at its first decision after looking, by the same table
/// context as [`raise_rate_line`], against one hand in two. A looked caller
/// is credited from that ([`share_floor`]): a player who keeps only one look
/// in eleven and calls it along is holding far more than the top three
/// quarters the bots otherwise assume of a looked caller.
const CONTINUE_RATE_LINE: u8 = 24;
const CONTINUE_RATE_PER: usize = 2;

fn continue_rate_line(live_opponents: usize) -> u8 {
    raise_rate_line(live_opponents) - RAISE_RATE_LINE + CONTINUE_RATE_LINE
}

/// The smallest share of the ranking a looked raise is credited with.
const MIN_RAISE_TOP: f64 = 0.02;

/// Scale the share of the ranking a looked seat is credited with
/// (`1 - floor`) by how often this player takes the action that earned the
/// credit, raising after looking ([`raise_rate_line`]) or keeping a looked
/// hand ([`continue_rate_line`]): `share` is that read's excess over its
/// baseline, in units of the baseline (−1 = never, +1 = twice as often).
/// Taking it only with the best hands that often is the strongest range
/// the frequency allows, so a player who raises two looks in three cannot
/// hold only the top 40%, and one who raises one look in fourteen holds far
/// better than that. No read (0) leaves the floor unchanged.
fn share_floor(floor: f64, share: f64) -> f64 {
    if !share.is_finite() {
        return floor;
    }
    let top = (1.0 - floor) * (1.0 + share.clamp(-1.0, 1.0));
    1.0 - top.clamp(MIN_RAISE_TOP, 1.0)
}

/// After settlement: one observation per human whose line at least one bot
/// had to answer. Net and risk are in antes; 喜钱 is left out of the net
/// because it rewards the cards, not the betting line.
pub fn observe_settled(
    hand: &Hand,
    humans: impl Iterator<Item = (usize, uuid::Uuid)>,
    beans: bool,
) {
    let Some(outcome) = hand.outcome.as_ref() else {
        return;
    };
    let humans: Vec<_> = humans.collect();
    let ante = hand.cfg.ante.max(1) as f64;
    for &(seat, user) in &humans {
        // Their stored reads load in the background for the next hands.
        crate::bot_adapt_store::want(user);
        let Some(line) = line(hand, seat) else {
            continue;
        };
        let Some(me) = hand.participant(seat) else {
            continue;
        };
        let actor = |entry: &LogEntry| match entry {
            LogEntry::Look { seat }
            | LogEntry::Call { seat, .. }
            | LogEntry::Raise { seat, .. }
            | LogEntry::Fold { seat, .. }
            | LogEntry::Compare { seat, .. } => Some(*seat),
            _ => None,
        };
        let first_raise = hand
            .log
            .iter()
            .position(|e| matches!(e, LogEntry::Raise { seat: s, .. } if *s == seat));
        let bot_answered = first_raise.is_some_and(|i| {
            hand.log[i + 1..]
                .iter()
                .filter_map(actor)
                .any(|s| s != seat && !humans.iter().any(|(h, _)| *h == s))
        });
        if !bot_answered {
            continue;
        }
        let bonus = bonus_net(hand, seat);
        let delta = outcome
            .deltas
            .iter()
            .find(|(s, _)| *s == seat)
            .map_or(0, |(_, d)| *d);
        let net = (delta - bonus) as f64 / ante;
        let contested = (outcome.showdown && me.active())
            || hand.log.iter().any(|e| {
                matches!(e, LogEntry::Compare { seat: a, target: b, .. } if *a == seat || *b == seat)
            });
        let outcome = match (net > 0.0, contested) {
            (true, false) => crate::bot_adapt::Outcome::Uncontested,
            (true, true) => crate::bot_adapt::Outcome::ContestedWon,
            (false, _) => crate::bot_adapt::Outcome::ContestedLost,
        };
        crate::bot_adapt::observe(crate::bot_adapt::Observation {
            game: crate::bot_adapt::Game::Zjh,
            beans,
            line,
            user,
            risked: me.contributed as f64 / ante,
            net,
            outcome,
        });
    }
    observe_bot_raises(hand, &humans, beans);
    observe_raise_rates(hand, &humans, beans);
}

/// Score each human's looked hand, in a hand with a bot dealt in: a raise
/// after looking or not, in the table context of its look
/// ([`raise_rate_line`], [`Raises::live`]). A hand says nothing when the
/// human never acted after looking, could not raise at its first decision
/// after looking (the level at the payment cap) or went all-in (a raise may
/// never have been affordable). A timeout fold after looking counts as not
/// raising: looking is voluntary, and letting the clock fold weak hands must
/// not hide them.
fn observe_raise_rates(hand: &Hand, humans: &[(usize, uuid::Uuid)], beans: bool) {
    let bot_dealt = hand
        .players
        .iter()
        .any(|p| !humans.iter().any(|(s, _)| *s == p.seat));
    if hand.outcome.is_none() || !bot_dealt {
        return;
    }
    let max_looked_level = hand.cfg.level_cap();
    for &(seat, user) in humans {
        let raises = Raises::of(hand, seat);
        let Some(live) = raises.live else {
            continue;
        };
        let raised = raises.top_looked().is_some();
        // The first decision after looking, and whether a raise was legal
        // there.
        let mut looked = false;
        let mut level = hand.cfg.ante;
        // `(a raise was legal, it was a fold)` at that decision.
        let mut first: Option<(bool, bool)> = None;
        let mut all_in = false;
        for entry in &hand.log {
            match entry {
                LogEntry::Look { seat: s } if *s == seat => looked = true,
                LogEntry::AllInShowdown { seat: s, .. } if *s == seat => {
                    all_in = true;
                }
                LogEntry::Fold { seat: s, .. }
                | LogEntry::Call { seat: s, .. }
                | LogEntry::Compare { seat: s, .. }
                | LogEntry::Raise { seat: s, .. }
                    if *s == seat && looked && first.is_none() =>
                {
                    first = Some((
                        level < max_looked_level,
                        matches!(entry, LogEntry::Fold { .. }),
                    ));
                }
                _ => {}
            }
            if let LogEntry::Raise { level: l, .. } = entry {
                level = *l;
            }
        }
        let Some((could_raise, folded)) = first else {
            continue;
        };
        crate::bot_adapt::observe_rate(
            crate::bot_adapt::Game::Zjh,
            beans,
            continue_rate_line(live),
            user,
            CONTINUE_RATE_PER,
            !folded,
        );
        if raised || (could_raise && !all_in) {
            crate::bot_adapt::observe_rate(
                crate::bot_adapt::Game::Zjh,
                beans,
                raise_rate_line(live),
                user,
                RAISE_RATE_PER,
                raised,
            );
        }
    }
}

/// [`crate::bot_adapt`] line of a looked bot's heads-up raise into a human
/// (bluffs and value alike), read by [`raise_plan`]. Human lines use 0..=9
/// and 14..=23 ([`line`]), the rate reads 11..=13 ([`raise_rate_line`]) and
/// 24..=26 ([`continue_rate_line`]).
const BOT_RAISE_LINE: u8 = 10;

/// `seat`'s net 喜钱 in this hand: collected minus paid.
fn bonus_net(hand: &Hand, seat: usize) -> i64 {
    hand.log
        .iter()
        .map(|e| match e {
            LogEntry::Bonus {
                seat: s,
                amount,
                payments,
                ..
            } => {
                let paid: u64 = payments
                    .iter()
                    .filter(|(p, _)| *p == seat)
                    .map(|(_, a)| a)
                    .sum();
                let got = if *s == seat { *amount } else { 0 };
                got as i64 - paid as i64
            }
            _ => 0,
        })
        .sum()
}

/// Score each bot's first looked raise made heads-up against a human (the
/// spot [`raise_plan`] prices): the human's next action folding counts as an
/// uncontested line (the bots should raise into this human more); the human
/// continuing and winning the hand while the bot lost counts as
/// [`crate::bot_adapt::Outcome::OpenLost`] (raise less without a hand).
/// Anything else says nothing. Net and risk are the bot's, in antes, 喜钱
/// left out like [`observe_settled`].
fn observe_bot_raises(hand: &Hand, humans: &[(usize, uuid::Uuid)], beans: bool) {
    use crate::bot_adapt::{observe, Game, Observation, Outcome};
    let Some(outcome) = hand.outcome.as_ref() else {
        return;
    };
    if humans.is_empty() {
        return;
    }
    let ante = hand.cfg.ante.max(1) as f64;
    let is_human = |seat: usize| humans.iter().any(|(s, _)| *s == seat);
    let delta = |seat: usize| {
        outcome
            .deltas
            .iter()
            .find(|(s, _)| *s == seat)
            .map_or(0, |(_, d)| *d)
    };
    // The seat whose action an entry is (a compare loser's fold is implied,
    // not logged, so a compare always counts as the initiator continuing).
    let actor = |entry: &LogEntry| match entry {
        LogEntry::Call { seat, .. }
        | LogEntry::Raise { seat, .. }
        | LogEntry::Fold { seat, .. }
        | LogEntry::Compare { seat, .. }
        | LogEntry::AllInShowdown { seat, .. } => Some(*seat),
        _ => None,
    };
    for bot in hand.players.iter().filter(|p| !is_human(p.seat)) {
        let risked = bot.contributed as f64 / ante;
        if risked <= 0.0 {
            continue;
        }
        let net = (delta(bot.seat) - bonus_net(hand, bot.seat)) as f64 / ante;
        // The bot's first looked raise while it and one human were the only
        // seats left.
        let mut looked = false;
        let mut out: Vec<usize> = Vec::new();
        let mut first = None;
        for (i, entry) in hand.log.iter().enumerate() {
            match entry {
                LogEntry::Look { seat } if *seat == bot.seat => looked = true,
                LogEntry::Fold { seat, .. } => out.push(*seat),
                LogEntry::Compare {
                    seat,
                    target,
                    winner,
                    ..
                } => out.push(if winner == seat { *target } else { *seat }),
                LogEntry::Raise { seat, .. } if *seat == bot.seat && looked => {
                    let live: Vec<usize> = hand
                        .players
                        .iter()
                        .map(|p| p.seat)
                        .filter(|s| !out.contains(s))
                        .collect();
                    if let [a, b] = live[..] {
                        let other = if a == bot.seat { b } else { a };
                        if let Some(&(_, user)) = humans.iter().find(|(s, _)| *s == other) {
                            first = Some((i, other, user));
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((at, seat, user)) = first {
            // The human's own answer to this raise: their next action. A
            // timeout fold (away or disconnected) says nothing.
            if let Some(answer) = hand.log[at + 1..].iter().find(|e| actor(e) == Some(seat)) {
                if matches!(answer, LogEntry::Fold { timeout: true, .. }) {
                    continue;
                }
                let folded = matches!(answer, LogEntry::Fold { .. });
                let human_won =
                    delta(seat) > 0 && hand.participant(seat).is_some_and(|p| p.active());
                let outcome = if folded && net > 0.0 {
                    Outcome::Uncontested
                } else if !folded && human_won && net < 0.0 {
                    Outcome::OpenLost
                } else {
                    continue;
                };
                observe(Observation {
                    game: Game::Zjh,
                    beans,
                    line: BOT_RAISE_LINE,
                    user,
                    risked,
                    net,
                    outcome,
                });
            }
        }
    }
}

/// An opponent's modelled fold share to a bot raise under the bots' read of
/// raising into that player `s` ([`BOT_RAISE_LINE`]):
/// toward none as answered raises keep losing, toward [`RAISE_FOLD_CAP`] as
/// they keep taking pots. Same shape as the Hold'em opening read.
fn raise_fold(fold: f64, s: f64) -> f64 {
    let fold = fold.clamp(0.0, 1.0);
    if !s.is_finite() {
        return fold;
    }
    if s < 0.0 {
        fold * (1.0 + s.max(-1.0))
    } else {
        fold + s.min(1.0) * (RAISE_FOLD_CAP - fold).max(0.0)
    }
}

/// Highest fold share a fully positive raise read assumes.
const RAISE_FOLD_CAP: f64 = 0.75;

/// Shift a range floor by the counter-exploitation pressure: positive (the
/// line keeps winning when bots fold) assumes a weaker range, negative (bots
/// keep paying it off) a stronger one. Bounded both ways: a paid-off line
/// tightens toward 0.9, a raise no bot makes for value (floor from 0.85,
/// [`looked_raise_floor`]) toward [`BIG_RAISE_CEILING`], so even a fully
/// paid-off line is credited with the top few percent.
fn adapted_floor(floor: f64, pressure: f64) -> f64 {
    if pressure > 0.0 {
        floor * (1.0 - 0.8 * pressure)
    } else {
        let ceiling = if floor >= 0.85 {
            BIG_RAISE_CEILING
        } else {
            0.9
        };
        floor + (ceiling - floor).max(0.0) * 0.6 * -pressure
    }
}

/// See [`adapted_floor`].
const BIG_RAISE_CEILING: f64 = 0.97;

/// [`adapted_floor`] for a whole range: a line that keeps taking pots also
/// holds more bluffs (toward [`AIR_CAP`]), one the bots keep paying off
/// fewer (toward none).
fn adapted(signal: Signal, pressure: f64) -> Signal {
    let p = if pressure.is_finite() {
        pressure.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let air = if signal.air <= 0.0 {
        0.0
    } else if p > 0.0 {
        signal.air + (AIR_CAP - signal.air).max(0.0) * p
    } else {
        signal.air * (1.0 + p)
    };
    Signal {
        floor: adapted_floor(signal.floor, pressure),
        air,
    }
}

/// Ranking floor credited to a seat that raised to `level` after looking.
/// Below five antes (the bots' own small value sizes) the top 40%, from five
/// to ten (up to their largest) the top quarter. Above ten antes no bot
/// raises for value, and at the top quarter the bots called such raises
/// with any pair: on the hosted tables, 11-15..17, one player's seven looked raises to 35–100
/// antes held 顺金, 豹子, three 金花, a straight and a pair, and the bots paid
/// 2093 antes into them with KK/AA, straights and a low flush. The credit
/// grows with the size from eleven antes; a mid-size raise is the cheapest
/// steal, so it is credited least (simulated against a player stealing at
/// 11–20 antes besides those value raises, 0.8 below 25 antes beat 0.85 in
/// 64 of 72 setups). A player
/// who raises big without the hand takes pots uncontested, which turns that
/// line's read positive and lowers the floor again ([`adapted_floor`]) in
/// proportion to pot over risk: within tens of uses for a mid-size steal,
/// barely at all at 50+ antes, where risking that much for the pot loses on
/// its own. The steepest credit (0.92) leaves no pair any equity, so a short
/// stack folds rather than all-ins against it.
fn looked_raise_floor(level: u64, ante: u64) -> f64 {
    match level / ante.max(1) {
        0..=4 => 0.6,
        5..=10 => 0.75,
        11..=24 => 0.8,
        25..=50 => 0.85,
        _ => 0.92,
    }
}

#[derive(Clone, Copy)]
struct Temperament {
    aggressive: bool,
}

impl Temperament {
    fn for_hand(context: &Context<'_>, seat: usize) -> Self {
        // Every bot plays the one strategy, which mixes a bolder and a
        // steadier mood. The mood is drawn per seat and hand, independent of
        // cards and public betting: UUIDv7 starts with a timestamp, its last
        // two bytes are random. Simulated, a table of one fixed mood lost
        // 0.4 to 1.2 antes a hand more to a learning opponent than the mix.
        let bytes = context.hand_id.as_bytes();
        let bits = u16::from_be_bytes([bytes[14], bytes[15]]);
        let aggressive = (bits >> (seat % 16)) & 1 == 0;
        Self { aggressive }
    }

    /// How much more looking has to be worth than calling blind, as a share
    /// of the pot, before this style looks: the bolder style keeps playing
    /// blind while a blind call still pays for itself. Not at a full table
    /// ([`CROWD`] + 2 live opponents or more), where the blind money of many
    /// seats is what a player who only continues with strong hands collects
    /// (simulated at ten seats, the margin there was worth about half an ante
    /// a hand to a learning opponent).
    fn blind_margin(self, live_opponents: usize) -> f64 {
        if self.aggressive && live_opponents < CROWD + 2 {
            0.1
        } else {
            0.0
        }
    }
}

/// Distinct hand values in ascending base order plus combo counts: global
/// and per card (combos containing that card), so removing our three cards
/// is an inclusion-exclusion over 3 single-card tables, 3 two-card scans of
/// the rest of the deck each, and our own hand.
struct Tables {
    index: std::collections::HashMap<HandValue, usize>,
    values: Vec<HandValue>,
    global: Vec<u32>,
    by_card: Vec<Vec<u16>>,
}

fn card_index(card: Card) -> usize {
    match card.rank {
        rules::SMALL_JOKER_RANK => 52,
        rules::BIG_JOKER_RANK => 53,
        _ => usize::from(card.suit) * 13 + usize::from(card.rank - 2),
    }
}

/// One table set per 赖子 setting: rank part 0 = no 赖子 rank, `rank - 1`
/// for 2..=14; the 大小王 rooms take the second half.
const SLOTS: usize = 28;
static TABLES: [OnceLock<Tables>; SLOTS] = [const { OnceLock::new() }; SLOTS];

/// `wild` is a validated room setting (rank 2..=14).
fn slot(wild: Wild) -> usize {
    wild.rank.map_or(0, |rank| usize::from(rank) - 1) + if wild.jokers { 14 } else { 0 }
}

fn tables(wild: Wild) -> &'static Tables {
    TABLES[slot(wild)].get_or_init(|| build_tables(wild))
}

fn build_tables(wild: Wild) -> Tables {
    let deck = rules::room_deck(wild);
    let n = deck.len();
    let mut values: Vec<HandValue> = Vec::new();
    let mut index = std::collections::HashMap::new();
    let mut combos = Vec::with_capacity(n * (n - 1) * (n - 2) / 6);
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                let value = rules::evaluate_with(&[deck[a], deck[b], deck[c]], wild);
                combos.push(([a, b, c], value));
                if let std::collections::hash_map::Entry::Vacant(entry) = index.entry(value) {
                    entry.insert(values.len());
                    values.push(value);
                }
            }
        }
    }
    // Base ranking (including A23 second); the 235 rule only matters in
    // head-to-head compares, which `equity` applies per value.
    values.sort_by(HandValue::base_cmp);
    for (i, value) in values.iter().enumerate() {
        index.insert(*value, i);
    }
    let mut global = vec![0u32; values.len()];
    let mut by_card = vec![vec![0u16; values.len()]; n];
    for (cards, value) in &combos {
        let i = index[value];
        global[i] += 1;
        for &card in cards {
            by_card[card][i] += 1;
        }
    }
    Tables {
        index,
        values,
        global,
        by_card,
    }
}

/// 五选三 opponent distribution per 赖子 setting: sampled best-three-of-five
/// counts over [`Tables::values`].
static FIVE_PICK: [OnceLock<Vec<u32>>; SLOTS] = [const { OnceLock::new() }; SLOTS];
const FIVE_PICK_SAMPLES: u32 = 40_000;

fn five_pick_counts(wild: Wild) -> &'static [u32] {
    FIVE_PICK[slot(wild)].get_or_init(|| {
        use rand::SeedableRng;
        let t = tables(wild);
        let deck = rules::room_deck(wild);
        // Fixed seed: the same table on every start, like the exact tables.
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5a4a_4835);
        let mut counts = vec![0u32; t.values.len()];
        for _ in 0..FIVE_PICK_SAMPLES {
            let five: Vec<Card> = rand::seq::index::sample(&mut rng, deck.len(), 5)
                .into_iter()
                .map(|i| deck[i])
                .collect();
            let (_, value) = rules::best_three(&five, wild);
            let i = t
                .values
                .binary_search_by(|v| v.base_cmp(&value))
                .expect("a best three is a three-card value");
            counts[i] += 1;
        }
        counts
    })
}

/// Builds the static tables once. The server calls this at startup so the
/// first looked decision of a hand never pays for the combo scan.
pub fn warm_up() {
    let _ = tables(Wild::default());
}

/// A 赖子 or 五选三 room's tables are built on a background thread when the
/// room is configured, so its bots' first looked decision does not pay for
/// the scan inside the room actor. At most one builder thread per setting.
pub fn prepare(wild: Wild, five_pick: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STARTED: [AtomicBool; SLOTS * 2] = [const { AtomicBool::new(false) }; SLOTS * 2];
    let i = slot(wild);
    let ready = if five_pick {
        FIVE_PICK[i].get().is_some()
    } else {
        TABLES[i].get().is_some()
    };
    let flag = &STARTED[i * 2 + usize::from(five_pick)];
    if ready || flag.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("zjh-bot-tables".into())
        .spawn(move || {
            let _ = tables(wild);
            if five_pick {
                let _ = five_pick_counts(wild);
            }
        });
    if spawned.is_err() {
        // The first decision builds them instead.
        flag.store(false, Ordering::Release);
    }
}

/// What one opponent may hold given our cards.
fn range_counts(v: &View, own: &[Card; 3]) -> std::borrow::Cow<'static, [u32]> {
    if v.five_pick {
        five_pick_counts(v.wild).into()
    } else {
        opponent_counts(own, v.wild).into()
    }
}

/// Opponent-hand distribution given our cards: counts per value index.
fn opponent_counts(own: &[Card; 3], wild: Wild) -> Vec<u32> {
    let t = tables(wild);
    let deck = rules::room_deck(wild);
    let own_idx = own.map(card_index);
    // Inclusion–exclusion over the combos holding at least one of our cards:
    // minus each single-card table, plus each two-card line, minus our hand.
    let mut counts: Vec<i64> = t.global.iter().map(|&c| i64::from(c)).collect();
    for &c in &own_idx {
        for (count, &with) in counts.iter_mut().zip(&t.by_card[c]) {
            *count -= i64::from(with);
        }
    }
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        for (k, &third) in deck.iter().enumerate() {
            if k == own_idx[i] || k == own_idx[j] {
                continue;
            }
            let value = rules::evaluate_with(&[own[i], own[j], third], wild);
            counts[t.index[&value]] += 1;
        }
    }
    counts[t.index[&rules::evaluate_with(own, wild)]] -= 1;
    counts
        .into_iter()
        .map(|c| u32::try_from(c).expect("inclusion-exclusion never goes negative"))
        .collect()
}

/// Public signals that narrow what a seat may hold.
#[derive(Clone, Copy)]
struct Signal {
    /// Lowest fraction of the ranking the seat's value hands start at, 0..1.
    floor: f64,
    /// Share of the seat's range that sits below `floor` instead, spread
    /// evenly: the bluffs and loose calls real players mix in.
    air: f64,
}

impl Signal {
    fn above(floor: f64) -> Self {
        Self { floor, air: 0.0 }
    }

    /// How often a hand at ranking fraction `x` beats this range.
    fn beaten_by(self, x: f64) -> f64 {
        let low = if self.floor > 0.0 {
            (x / self.floor).min(1.0)
        } else {
            0.0
        };
        let high = if self.floor < 1.0 {
            ((x - self.floor) / (1.0 - self.floor)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.air * low + (1.0 - self.air) * high
    }

    /// How often an unseen hand beats this range.
    fn unseen(self) -> f64 {
        self.air * (1.0 - self.floor / 2.0) + (1.0 - self.air) * (1.0 - self.floor) / 2.0
    }
}

/// How real players' looked ranges are credited. Measured over the 57 000
/// natural-deck hands the hosted tables dealt up to 2026-12-12 (seat cards
/// are in each finished hand's record), by strength percentile:
///
/// | line after looking | 10th | 25th | median | below any pair |
/// |---|---|---|---|---|
/// | first call | 0.52 | 0.67 | 0.80 | 37% |
/// | second call | 0.60 | 0.74 | 0.86 | 26% |
/// | fourth call | 0.62 | 0.80 | 0.92 | 18% |
/// | raise to 2–4 antes | 0.45 | 0.70 | 0.86 | 31% |
/// | raise to 25+ antes | 0.32 | 0.62 | 0.85 | 35% |
///
/// The size of a looked raise said nothing about the hand: a third of them
/// held less than a pair at every size, and the players kept a looked hand
/// about as often at 25 antes as at one. So a human's looked raise is
/// credited the same at every size, with a share of bluffs
/// ([`Signal::air`]); the bots' reads of each player ([`share_floor`],
/// [`adapted`]) move both from there. A looked caller is credited by how
/// many times it has paid the looked price.
const HUMAN_RAISE: Signal = Signal {
    floor: 0.7,
    air: 0.2,
};
const LOOKED_CALLS: [f64; 4] = [0.5, 0.56, 0.6, 0.65];
const LOOKED_CALL_AIR: f64 = 0.08;
/// Highest bluff share a line that keeps taking pots is credited with.
const AIR_CAP: f64 = 0.6;

/// Share of `counts` at or above the ranking floor that `own` beats.
fn equity(own: HandValue, counts: &[u32], floor: f64, wild: Wild) -> f64 {
    equity_of(own, counts, Signal::above(floor), wild)
}

/// How often `own` beats the range `signal` describes: its value hands at or
/// above the floor, and its [`Signal::air`] share below.
fn equity_of(own: HandValue, counts: &[u32], signal: Signal, wild: Wild) -> f64 {
    let t = tables(wild);
    let total: u32 = counts.iter().sum();
    let skip = (f64::from(total) * signal.floor) as u32;
    let (mut seen, mut live, mut won) = (0u32, 0u32, 0u32);
    let (mut low, mut low_won) = (0u32, 0u32);
    for (value, &count) in t.values.iter().zip(counts) {
        let take = count.saturating_sub(skip.saturating_sub(seen));
        seen += count;
        let beats = rules::compare(&own, value) == std::cmp::Ordering::Greater;
        low += count - take;
        live += take;
        if beats {
            low_won += count - take;
            won += take;
        }
    }
    let share = |won: u32, of: u32| {
        if of == 0 {
            0.0
        } else {
            f64::from(won) / f64::from(of)
        }
    };
    let air = if low == 0 { 0.0 } else { signal.air };
    air * share(low_won, low) + (1.0 - air) * share(won, live)
}

/// What calling blind and what looking first are worth to a blind bot now,
/// in chips against folding, counting this price and the pot as it stands.
///
/// Blind, an unseen hand wins as often as the ranges still in allow
/// (evenly among the blind seats) and pays the blind price. Looked, the bot
/// pays the looked price with the hands that can and folds the rest for
/// nothing; the value is the average over what it may find. Against one
/// blind opponent these are `(pot - level) / 2` and `pot² / (2 (pot + 2
/// level))` at a look multiplier of two, so looking wins exactly when the
/// pot is under twice the level.
fn blind_values(v: &View, call_cost: u64) -> (f64, f64) {
    let pot = v.pot as f64;
    let blind_cost = call_cost as f64;
    let looked_cost = (v.level * v.look_mult).min(v.bet_cap) as f64;
    let blind_seats = v.opponents.iter().filter(|o| !o.looked).count();
    let looked_seats = || v.opponents.iter().filter(|o| o.looked);
    let unseen: f64 =
        looked_seats().map(|o| o.signal.unseen()).product::<f64>() / (blind_seats + 1) as f64;
    let blind = unseen * (pot + blind_cost) - blind_cost;
    const STEPS: usize = 20;
    let looked = (0..STEPS)
        .map(|i| {
            let x = (i as f64 + 0.5) / STEPS as f64;
            let win = x.powi(blind_seats as i32)
                * looked_seats()
                    .map(|o| o.signal.beaten_by(x))
                    .product::<f64>();
            (win * (pot + looked_cost) - looked_cost).max(0.0)
        })
        .sum::<f64>()
        / STEPS as f64;
    (blind, looked)
}

/// Public state the bot is allowed to see: its own cards once looked, the
/// betting log, and each seat's public flags. No other seat's cards.
struct View {
    looked: bool,
    own: Option<([Card; 3], HandValue)>,
    five_pick: bool,
    round: u8,
    max_rounds: u8,
    wild: Wild,
    level: u64,
    ante: u64,
    look_mult: u64,
    bet_cap: u64,
    pot: u64,
    available: u64,
    opponents: Vec<Opponent>,
}

struct Opponent {
    seat: usize,
    looked: bool,
    /// Raised at least once after looking this hand.
    raised_looked: bool,
    signal: Signal,
    /// Counter-exploitation pressure on this seat's current line (0 = none).
    pressure: f64,
    /// The floor the raise model assumes: [`Signal::floor`], raised for a
    /// looked seat that already called a raise ([`CALLED_RAISE_FLOOR`]).
    raise_floor: f64,
    /// The bots' read of raising into this seat ([`BOT_RAISE_LINE`],
    /// [`raise_fold`]); 0 for a bot seat. The read scores a player's first
    /// answer to a raise, so once the seat has called one this hand a
    /// positive read no longer applies.
    raise_pressure: f64,
}

fn view(hand: &Hand, seat: usize, context: &Context<'_>) -> Option<View> {
    let me = hand.participant(seat)?;
    // A raise says something about a seat's cards only once it has looked:
    // a blind raise carries no card information, even after a later look.
    let mut looked_seats: Vec<usize> = Vec::new();
    // Strongest raise kind seen so far (1 = blind, 2 = looked); per seat, the
    // strongest kind it has called, and whether it was looked at the time.
    let mut raise_kind = 0u8;
    let mut called_raise: Vec<(usize, u8, bool)> = Vec::new();
    // One entry per call a seat paid at the looked price.
    let mut looked_calls: Vec<usize> = Vec::new();
    for entry in &hand.log {
        if let LogEntry::Call { seat, .. } = entry {
            if looked_seats.contains(seat) {
                looked_calls.push(*seat);
            }
        }
        match entry {
            LogEntry::Look { seat } => looked_seats.push(*seat),
            LogEntry::Raise { seat, .. } if looked_seats.contains(seat) => raise_kind = 2,
            LogEntry::Raise { .. } => raise_kind = raise_kind.max(1),
            LogEntry::Call { seat, .. } if raise_kind > 0 => {
                called_raise.push((*seat, raise_kind, looked_seats.contains(seat)));
            }
            _ => {}
        }
    }
    let compare_winners: Vec<usize> = hand
        .log
        .iter()
        .filter_map(|entry| match entry {
            LogEntry::Compare { winner, .. } => Some(*winner),
            _ => None,
        })
        .collect();
    let opponents = hand
        .players
        .iter()
        .filter(|p| p.active() && p.seat != seat)
        .map(|p| {
            let raises = Raises::of(hand, p.seat);
            let top_raise = raises.top_looked();
            // How often this player raises after looking, in the table
            // context of its look (0 = no read).
            let share = match (p.looked, top_raise, raises.live, context.human(p.seat)) {
                (true, Some(_), Some(live), Some(user)) => crate::bot_adapt::pressure(
                    crate::bot_adapt::Game::Zjh,
                    context.beans,
                    raise_rate_line(live),
                    Some(user),
                ),
                _ => 0.0,
            };
            let human = context.human(p.seat).is_some();
            let signal = match (p.looked, top_raise) {
                // A raise that seldom comes holds few bluffs.
                (true, Some(_)) if human => Signal {
                    floor: share_floor(HUMAN_RAISE.floor, share),
                    air: HUMAN_RAISE.air * (1.0 + share.clamp(-1.0, 0.0)),
                },
                (true, Some(level)) => {
                    Signal::above(share_floor(looked_raise_floor(level, hand.cfg.ante), share))
                }
                (true, None) => {
                    let calls = looked_calls.iter().filter(|s| **s == p.seat).count();
                    let floor = match calls.checked_sub(1) {
                        Some(paid) => LOOKED_CALLS[paid.min(LOOKED_CALLS.len() - 1)],
                        None => 0.25,
                    };
                    let floor = if compare_winners.contains(&p.seat) {
                        floor.max(0.5)
                    } else {
                        floor
                    };
                    // How seldom this player keeps a hand it looked at, once
                    // it has kept this one ([`Raises::kept`]). Only
                    // a tight read counts: crediting a player who keeps most
                    // hands with a weaker range also makes the bots' raise
                    // model expect more folds from it, the opposite of what a
                    // player who keeps most hands does (simulated against a
                    // calling station, the full read cost the bots 1.6 antes
                    // a hand).
                    let kept = match (raises.kept, raises.live, context.human(p.seat)) {
                        (true, Some(live), Some(user)) => crate::bot_adapt::pressure(
                            crate::bot_adapt::Game::Zjh,
                            context.beans,
                            continue_rate_line(live),
                            Some(user),
                        ),
                        _ => 0.0,
                    };
                    Signal {
                        floor: share_floor(floor, kept.min(0.0)),
                        air: if calls > 0 {
                            LOOKED_CALL_AIR * (1.0 + kept.clamp(-1.0, 0.0))
                        } else {
                            0.0
                        },
                    }
                }
                // A blind raise is made without seeing the cards: measured,
                // those hands are spread exactly like any three cards.
                (false, _) => Signal::above(0.0),
            };
            let pressure = context
                .human(p.seat)
                .and_then(|user| raise_line(&raises, hand.cfg.ante.max(1)).map(|line| (user, line)))
                .map_or(0.0, |(user, line)| {
                    crate::bot_adapt::pressure(
                        crate::bot_adapt::Game::Zjh,
                        context.beans,
                        line,
                        Some(user),
                    )
                });
            // Pots a player who seldom raises takes uncontested are mostly
            // the strong hands the bots should fold to, so the line read's
            // "bots fold too much" counts in proportion to the square of how
            // often the player raises against the one-in-three baseline.
            // Without this a player who raised only 顺子 or better at full
            // tables pushed his line read up whenever the bots folded, until
            // they called him often enough to lose (simulated at ten seats
            // and six rounds: such a player won 2.4 antes a hand against the
            // old bots, about 1.4 with a linear discount and about 0 with
            // the square; a player raising 9% of looks at random still lost
            // 2.4, against 4.4 before).
            let pressure = if pressure > 0.0 && share < 0.0 {
                pressure * (1.0 + share.max(-1.0)).powi(2)
            } else {
                pressure
            };
            let signal = adapted(signal, pressure);
            let floor = signal.floor;
            let raise_pressure = context.human(p.seat).map_or(0.0, |user| {
                crate::bot_adapt::pressure(
                    crate::bot_adapt::Game::Zjh,
                    context.beans,
                    BOT_RAISE_LINE,
                    Some(user),
                )
            });
            let calls = || called_raise.iter().filter(|(s, ..)| *s == p.seat);
            // Only a call made after looking says something about the cards.
            let raise_floor = match calls().filter(|c| c.2).map(|c| c.1).max() {
                Some(2) => floor.max(CALLED_RAISE_FLOOR),
                Some(_) => floor.max(CALLED_BLIND_RAISE_FLOOR),
                None => floor,
            };
            // Any call of a raise, blind or looked, was that first answer.
            let raise_pressure = if calls().next().is_some() {
                raise_pressure.min(0.0)
            } else {
                raise_pressure
            };
            Opponent {
                seat: p.seat,
                looked: p.looked,
                raised_looked: p.looked && top_raise.is_some(),
                signal,
                pressure,
                raise_floor,
                raise_pressure,
            }
        })
        .collect();
    Some(View {
        looked: me.looked,
        // Our own cards are read only once we have looked.
        own: if me.looked {
            Some((me.cards, me.value))
        } else {
            None
        },
        five_pick: hand.cfg.five_pick,
        round: hand.round,
        max_rounds: hand.cfg.max_rounds,
        wild: hand.cfg.wild(),
        level: hand.level,
        ante: hand.cfg.ante,
        look_mult: hand.cfg.look_mult,
        bet_cap: hand.cfg.payment_cap(true),
        pot: hand.pot,
        available: me.stack_start - me.contributed,
        opponents,
    })
}

/// Floor the raise model assumes for a looked seat that already called a
/// looked raise (it kept a hand worth paying a represented range with), and
/// for one that called only blind raises after looking.
const CALLED_RAISE_FLOOR: f64 = 0.7;
const CALLED_BLIND_RAISE_FLOOR: f64 = 0.55;
/// Share of blind seats assumed to look when a raise reaches them (and then
/// fold like a looked seat); the rest pay it blind.
const BLIND_LOOK_SHARE: f64 = 0.5;
/// Share of the showdown equity a called raise is assumed to keep: a raise
/// that gets called is often given up at a later price, not shown down.
const CALLED_REALIZE: f64 = 0.75;
/// Raised-to levels in antes for the hands that beat nearly every range still
/// in, above the ordinary [`RAISE_MULTS`] rungs.
const BIG_RAISES: [u64; 2] = [20, 50];
/// A raise is chosen over the base action only when it is worth at least
/// this share of the pot more, so a near tie keeps the base decision.
const RAISE_EDGE: f64 = 0.05;

/// The ranking floor a looked bot's raise to `level` is assumed to be
/// credited with: about half of what the bots themselves read into a looked
/// raise at the bots' own sizes ([`looked_raise_floor`]: 0.6, 0.75 from five
/// antes, up to ten). People call a raise with a
/// pair far more often than a full-credit reader would fold it (simulated: a
/// pair-or-fold player beat full credit by about 6 antes a bluff).
fn represented(v: &View, level: u64) -> f64 {
    if level >= v.ante * RAISE_MULTS[2] {
        0.45
    } else {
        0.3
    }
}

/// A looked bot's best heads-up raise for its fold equity, as `(level,
/// expected chips)` relative to folding now; `None` when no candidate fits.
///
/// The opponent continues with the part of its range that beats the range
/// the raise represents ([`represented`]) often enough for the price of the
/// call, the rest folds; a blind opponent looks first with
/// [`BLIND_LOOK_SHARE`] and otherwise pays blind. The bots' read of raising
/// into that player ([`raise_fold`]) then bends the fold share, so a player
/// who keeps calling and winning soon gets no bluffs. Our equity against the
/// hands that call comes from `equity(floor)`. Candidates are the value-raise
/// sizes, costing at most `max_cost`.
///
/// Heads-up only: with more players everyone has to fold, and a called raise
/// builds the pot for the strongest hand still in (simulated against a
/// pair-or-fold player, multiway raises turned the bots' +0.7 antes a hand
/// into −0.35). Never into a seat that raised after looking: its range
/// already sits where a raise would push it.
fn raise_plan(
    v: &View,
    legal: &Legal,
    max_cost: u64,
    equity: impl Fn(f64) -> f64,
) -> Option<(u64, f64)> {
    let [o] = v.opponents.as_slice() else {
        return None;
    };
    if o.raised_looked {
        return None;
    }
    let pot = v.pot as f64;
    // Only the levels a value raise lands on (rungs 0, 1 and 3 of
    // `RAISE_MULTS`, see `decide`), so a size never marks a bluff.
    let sizes = [
        RAISE_MULTS[0],
        RAISE_MULTS[1],
        RAISE_MULTS[3],
        BIG_RAISES[0],
    ]
    .map(|m| m * v.ante);
    let mut best: Option<(u64, f64)> = None;
    for option in legal
        .raises
        .iter()
        .filter(|r| sizes.contains(&r.level) && r.cost <= max_cost)
    {
        let cost = option.cost as f64;
        let pot_after = pot + cost;
        let rep = represented(v, option.level);
        // A blind caller who looks first faces the room's looked price.
        let looked_cost = (option.level * v.look_mult).min(v.bet_cap) as f64;
        let need = looked_cost / (pot_after + looked_cost);
        let threshold = rep + need * (1.0 - rep);
        let floor = if o.looked { o.raise_floor } else { 0.0 };
        let looked_fold = if floor >= 1.0 {
            0.0
        } else {
            ((threshold - floor) / (1.0 - floor)).clamp(0.0, 1.0)
        };
        let look = if o.looked { 1.0 } else { BLIND_LOOK_SHARE };
        // The read bends the looked share that folds; the calling range is
        // the rest of the looked range above the bent threshold, so a higher
        // fold share also means stronger callers.
        let looked_fold = (raise_fold(look * looked_fold, o.raise_pressure) / look).min(1.0);
        let fold = look * looked_fold;
        let threshold = floor + looked_fold * (1.0 - floor);
        // Who is left when it continues: a looked hand above the threshold,
        // or (blind) any hand paying blind.
        let looked_on = look * (1.0 - looked_fold);
        let blind_on = 1.0 - look;
        let on = looked_on + blind_on;
        let ev = if on <= 0.0 {
            pot
        } else {
            let beat = (looked_on * equity(threshold) + blind_on * equity(o.raise_floor)) / on;
            let pays = (looked_on * looked_cost + blind_on * option.level as f64) / on;
            fold * pot + on * (CALLED_REALIZE * beat * (pot_after + pays) - cost)
        };
        if best.is_none_or(|(_, b)| ev > b) {
            best = Some((option.level, ev));
        }
    }
    best
}

/// Internal diagnostics only; never included in a player snapshot.
pub struct Decision {
    pub action: Action,
    pub reason: &'static str,
    pub win_probability: Option<f64>,
}

impl Decision {
    fn new(action: Action, reason: &'static str) -> Self {
        Self {
            action,
            reason,
            win_probability: None,
        }
    }
}

fn opponent_equities(v: &View, own: HandValue, counts: &[u32]) -> Vec<(usize, f64)> {
    v.opponents
        .iter()
        .map(|o| (o.seat, equity_of(own, counts, o.signal, v.wild)))
        .collect()
}

fn price_all_in(
    hand: &Hand,
    seat: usize,
    cost: u64,
    equities: &[(usize, f64)],
    action: Action,
) -> Decision {
    let expected_payout = hand.all_in_expected_payout(seat, |opponent| {
        equities
            .iter()
            .find(|(s, _)| *s == opponent)
            .map_or(0.0, |(_, equity)| *equity)
    });
    let pays = expected_payout >= cost as f64;
    Decision {
        action: if pays { action } else { Action::Fold },
        reason: if pays { "all_in_odds" } else { "all_in_fold" },
        win_probability: Some(equities.iter().map(|(_, equity)| equity).product()),
    }
}

pub fn decide<R: Rng + ?Sized>(
    hand: &Hand,
    seat: usize,
    context: &Context<'_>,
    rng: &mut R,
) -> Decision {
    let temperament = Temperament::for_hand(context, seat);
    let legal = hand.legal(seat);
    let Some(v) = view(hand, seat, context) else {
        return Decision::new(Action::Fold, "not_actionable");
    };
    if !legal.your_turn {
        return Decision::new(Action::Fold, "not_actionable");
    }
    // 五选三: the room picks right after a bot looks; never bet unpicked.
    if legal.can_pick {
        if let Some((keep, _)) = hand.keep_slots(seat) {
            return Decision::new(Action::Pick { keep }, "five_pick_keep");
        }
    }
    let Some(call_cost) = legal.call_cost else {
        let Some(left) = legal.all_in_cost else {
            return Decision::new(Action::Fold, "all_in_unavailable");
        };
        let Some((own, own_value)) = v.own else {
            return Decision::new(Action::Look, "short_stack_look");
        };
        let counts = range_counts(&v, &own);
        let equities = opponent_equities(&v, own_value, &counts);
        return price_all_in(hand, seat, left, &equities, Action::AllIn);
    };

    if !v.looked {
        if legal.all_in_cost.is_some() {
            // An exact-stack call also forces a showdown. Look for free
            // before deciding whether to commit the remaining chips.
            return Decision::new(Action::Look, "short_stack_look");
        }
        // Stay blind or look, by what each is worth ([`blind_values`]).
        // Looking is free but doubles every later price, so it pays only
        // when the hands it lets the bot fold save more than that: against
        // blind opponents alone, when the pot is under twice the level; with
        // a looked opponent credited with a strong range, almost always.
        let (blind, looked) = blind_values(&v, call_cost);
        if blind <= 0.0
            || looked > blind + temperament.blind_margin(v.opponents.len()) * v.pot as f64
        {
            return Decision::new(Action::Look, "blind_value_look");
        }
        // A small blind raise now and then. Pricing blind raises by fold
        // equity lost to a pair-or-fold player in simulation (it continues
        // only with the hands that beat a blind raiser), so blind raises stay
        // a plain mix.
        let raise_chance = if temperament.aggressive { 0.12 } else { 0.02 };
        if let Some(raise) = legal
            .raises
            .iter()
            .find(|r| r.level <= v.ante * 2 && r.cost <= v.available / 8)
        {
            if rng.gen_bool(raise_chance) {
                return Decision::new(Action::Raise { level: raise.level }, "blind_raise");
            }
        }
        return Decision::new(Action::Call, "blind_call");
    }

    let (own, own_value) = v.own.expect("looked");
    let counts = range_counts(&v, &own);
    let equities = opponent_equities(&v, own_value, &counts);
    let p_win: f64 = equities.iter().map(|(_, e)| e).product();
    let choose = |action, reason| Decision {
        action,
        reason,
        win_probability: Some(p_win),
    };
    let rounds_left = f64::from(v.max_rounds.saturating_sub(v.round));
    let pot = v.pot as f64;
    let cost = call_cost as f64;

    // Strong hands raise; the rung grows with equity. Near a threshold the
    // choice is mixed so the bot is not an open book.
    let jitter = rng.gen_range(-0.04..0.04);
    let aggression = if temperament.aggressive { 0.06 } else { -0.05 };
    let raise_equity = p_win + jitter + aggression;
    // Real players keep a looked hand about as often at 25 antes as at one
    // ([`HUMAN_RAISE`]), so the best hands ask for more than the ordinary
    // rungs. [`raise_plan`] bluffs at the first of these sizes too.
    let big = if raise_equity >= 0.97 {
        Some(BIG_RAISES[1])
    } else if raise_equity >= 0.95 {
        Some(BIG_RAISES[0])
    } else {
        None
    };
    let raise_rung = if raise_equity >= 0.92 {
        3
    } else if raise_equity >= 0.8 {
        1
    } else if raise_equity >= 0.62 {
        0
    } else {
        usize::MAX
    };
    let raise_chance = if temperament.aggressive { 0.75 } else { 0.40 };
    if raise_rung != usize::MAX && rng.gen_bool(raise_chance) {
        // The highest legal rung at or below the one equity asks for; when the
        // table is already past it, the hand is not strong enough to re-raise.
        let wanted = big.unwrap_or(RAISE_MULTS[raise_rung.min(RAISE_MULTS.len() - 1)]) * v.ante;
        if let Some(level) = legal
            .raises
            .iter()
            .map(|r| r.level)
            .filter(|&l| l <= wanted)
            .max()
        {
            return choose(Action::Raise { level }, "value_raise");
        }
    }

    // Blind humans get time to participate. Prefer bots or looked players;
    // never initiate a compare against a blind human in the first 3 rounds.
    // After that, at most one attempt per human in a hand, across all bots.
    // Short-stack heads-up all-in above remains the required escape hatch.
    let can_compare = !legal.compare_targets.is_empty();
    let blind_opponents = v.opponents.iter().filter(|o| !o.looked).count();
    // Preserve value against multiple blind ranges while there is time and
    // stack to keep betting. One round left includes round 2 of the default
    // three-round room. This uses equity, never a named hand such as AK.
    let hold_multiway = blind_opponents >= 2
        && v.level <= v.ante * RAISE_MULTS[0]
        && rounds_left >= 1.0
        && p_win >= 0.62
        && legal.compare_cost.is_some_and(|compare_cost| {
            v.available as f64 >= compare_cost as f64 + cost * rounds_left
        });
    if hold_multiway {
        return choose(Action::Call, "hold_multiway");
    }
    // Conservative fee screen, not exact multiway EV: beating the chosen
    // target alone does not win a multiway pot. Price the risk using our
    // existing all-opponent equity heuristic and the actual legal fee.
    let compare_priced_in = legal
        .compare_cost
        .is_some_and(|compare_cost| p_win * (pot + compare_cost as f64) >= compare_cost as f64);
    let last_round = v.round >= v.max_rounds;
    let heads_up = v.opponents.len() == 1;
    let blind_human = |o: &Opponent| !o.looked && context.human(o.seat).is_some();
    if can_compare && compare_priced_in && !(heads_up && last_round) {
        let preferred = v
            .opponents
            .iter()
            .any(|o| legal.compare_targets.contains(&o.seat) && !blind_human(o));
        let target = v
            .opponents
            .iter()
            .filter(|o| {
                if !legal.compare_targets.contains(&o.seat) {
                    return false;
                }
                if !blind_human(o) {
                    return true;
                }
                let already_targeted = hand.log.iter().any(
                    |entry| matches!(entry, LogEntry::Compare { target, .. } if *target == o.seat),
                );
                !preferred && v.round > 3 && !already_targeted
            })
            .min_by(|a, b| b.signal.unseen().total_cmp(&a.signal.unseen()));
        if let Some(target) = target {
            let e = equities
                .iter()
                .find(|(s, _)| *s == target.seat)
                .map_or(0.0, |(_, e)| *e);
            let protected = blind_human(target);
            let threshold = if protected {
                0.78
            } else if heads_up {
                0.55
            } else {
                0.68
            };
            let compare_chance = match (protected, temperament.aggressive) {
                (true, true) => 0.08,
                (true, false) => 0.04,
                (false, true) => 0.45,
                (false, false) => 0.25,
            };
            if e + jitter >= threshold && rng.gen_bool(compare_chance) {
                return choose(
                    Action::Compare {
                        target: target.seat,
                    },
                    "compare_priced_in",
                );
            }
        }
    }

    if let Some(left) = legal.all_in_cost {
        return price_all_in(hand, seat, left, &equities, Action::Call);
    }

    // Pot odds with the remaining rounds priced in. Later rounds cost us
    // `future`, but an opponent who stays in pays into the same pot, so the
    // price is matched on the winning side too; charging it only to us made
    // even a 豹子 fold to a round-one max raise in a long room.
    let future_cost = if temperament.aggressive { 0.20 } else { 0.35 };
    // Against a line that keeps winning when bots fold, the opponent's future
    // payments are as likely to be bluffs as ours are to be wasted: stop
    // charging them only to our side (bounded by the line's pressure).
    let exploited = v
        .opponents
        .iter()
        .map(|o| o.pressure)
        .fold(0.0f64, f64::max);
    let future = cost * future_cost * rounds_left * (1.0 - exploited);

    // Raise without a value hand when the fold equity beats the base action
    // (a semi-bluff keeps its showdown share, so middling hands raise more
    // often than air). The model and the bots' read of raising into each
    // human are in [`raise_plan`]; value hands keep their own path above.
    if raise_rung == usize::MAX {
        let raise_equity = |floor: f64| equity(own_value, &counts, floor, v.wild);
        if let Some((level, ev)) = raise_plan(&v, &legal, v.available / 4, raise_equity) {
            let call_ev = p_win * (pot + cost + future) - cost - future;
            let mix = if temperament.aggressive { 0.85 } else { 0.55 };
            if ev > call_ev.max(0.0) + RAISE_EDGE * pot && rng.gen_bool(mix) {
                return choose(Action::Raise { level }, "bluff_raise");
            }
        }
        // A small raise now and then whatever the model says: a raise does
        // not announce a premium hand, and heads-up the read of raising into
        // each player ([`observe_bot_raises`]) keeps learning who folds more
        // than the model assumes. Never into a seat that raised after looking.
        let probe = if temperament.aggressive { 0.035 } else { 0.005 };
        let looked_raiser = v.opponents.iter().any(|o| o.raised_looked);
        if !looked_raiser && (0.18..0.62).contains(&p_win) && rng.gen_bool(probe) {
            let sizes = [RAISE_MULTS[0], RAISE_MULTS[1], RAISE_MULTS[3]].map(|m| m * v.ante);
            if let Some(raise) = legal
                .raises
                .iter()
                .find(|r| sizes.contains(&r.level) && r.cost <= v.available / 8)
            {
                return choose(Action::Raise { level: raise.level }, "bluff_probe");
            }
        }
    }
    if p_win * (pot + cost + future) + jitter * cost >= cost + future {
        return choose(
            Action::Call,
            if can_compare && !compare_priced_in {
                "compare_price_call"
            } else {
                "pot_odds_call"
            },
        );
    }
    // A cheap blind-priced call with several rounds left keeps a live hand.
    if !can_compare && v.round == 1 && call_cost <= v.ante * 2 && p_win >= 0.2 {
        return choose(Action::Call, "early_cheap_call");
    }
    choose(Action::Fold, "pot_odds_fold")
}
