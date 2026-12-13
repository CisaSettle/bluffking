//! What a player's called flop and turn all-ins turn out to hold.
//!
//! The all-in estimator prices a call against a shove range whose weak and
//! middle parts come from the population ([`all_in`]'s shove floors). Players
//! differ around that average: prod 2026-12-01…11, among the players with at
//! least ten heads-up turn shoves the share holding a hand above the 85th
//! percentile ran from 8% to 46% (population 33%), and the share below the
//! median from 0% to 77%. Against the most value-heavy of them the bots
//! called 350 bb with a queen-high flush draw and 284 bb with king high. The
//! online line pressure did not tell them apart: one cell takes the pots a
//! shove won uncontested (positive) and the ones it was called in and held
//! up (negative), which cancel for a player who does both, and a Shark only
//! uses the part of a personal read beyond one maximal update.
//!
//! A called all-in before the river always reaches showdown with every hand
//! tabled, and a bot's decision to call never depends on the shover's cards,
//! so within one situation the tabled hands are an unbiased sample of what
//! the player shoves there (the population's called shoves hold the same
//! bands as all of its shoves, situation by situation). This module keeps
//! them per player in the cross-table profile, for shoves made with one
//! opponent left: the street, whether the shove opened the betting or went
//! over a wager, and the class of the hand on the board at that moment (the
//! strength bands and strong-draw test of the floors). [`bands`] moves the
//! population bands of that situation toward the player's tabled shares,
//! in both directions: a player who shoves value is called tighter, one who
//! shoves draws and air wider. The window keeps the latest showdowns only,
//! so a change of style replaces the read.
//!
//! Inputs are public: the tabled cards of past showdowns and this hand's
//! public actions.

use super::*;

/// Holding classes of a tabled shove on the board it was made on: below the
/// median holding without and with a strong draw, between the median and
/// the 85th percentile without and with one, and above.
pub const CLASSES: usize = 5;
const STRONG: u8 = 4;

/// Showdowns kept per situation, three bits each.
const WINDOW: u8 = 20;

/// The latest tabled shoves of one situation, newest in the low bits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabledShoves {
    pub seen: u8,
    pub recent: u64,
}

impl TabledShoves {
    const MASK: u64 = (1 << (3 * WINDOW as u32)) - 1;

    pub fn observe(&mut self, class: u8) {
        self.recent = ((self.recent << 3) | u64::from(class.min(STRONG))) & Self::MASK;
        self.seen = self.seen.saturating_add(1).min(WINDOW);
    }

    /// History where every showdown in `self` came before those in `later`.
    pub fn then(self, later: Self) -> Self {
        let n = u32::from(later.seen.min(WINDOW));
        Self {
            seen: (u32::from(self.seen) + n).min(u32::from(WINDOW)) as u8,
            recent: (self.recent.checked_shl(3 * n).unwrap_or(0) | later.recent) & Self::MASK,
        }
    }

    fn counts(self) -> [f64; CLASSES] {
        let mut counts = [0.0; CLASSES];
        for i in 0..u32::from(self.seen.min(WINDOW)) {
            let class = ((self.recent >> (3 * i)) & 7) as usize;
            counts[class.min(CLASSES - 1)] += 1.0;
        }
        counts
    }
}

/// `[flop, turn][opening shove, shove over a wager]`.
pub type ShoveReads = [[TabledShoves; 2]; 2];

/// Reads of two histories, `earlier` first.
pub fn merged(earlier: Option<ShoveReads>, later: Option<ShoveReads>) -> Option<ShoveReads> {
    match (earlier, later) {
        (Some(first), Some(last)) => Some(std::array::from_fn(|street| {
            std::array::from_fn(|raise| first[street][raise].then(last[street][raise]))
        })),
        (first, last) => last.or(first),
    }
}

fn street_index(street: Street) -> Option<usize> {
    match street {
        Street::Flop => Some(0),
        Street::Turn => Some(1),
        _ => None,
    }
}

/// The class of `hole` on `board` (a flop or a turn): its strength band among
/// all other holdings, as the shove floors band a range, and whether a hand
/// below the top band holds a strong draw.
pub fn class(hole: HoleCards, board: &BoardCards) -> u8 {
    let known = board
        .iter()
        .fold(all_in::mask(hole), |m, c| m | all_in::card_bit(c));
    let deck = terminal::unseen_cards(known);
    let eval = engine::eval::board_eval(board);
    let own = engine::eval::rank_with_board(&eval, &hole);
    let (mut weaker, mut all) = (0usize, 0usize);
    for (i, &a) in deck.iter().enumerate() {
        for &b in &deck[i + 1..] {
            all += 1;
            weaker +=
                usize::from(engine::eval::rank_with_board(&eval, &HoleCards::new(a, b)) < own);
        }
    }
    let below = weaker as f64 / all.max(1) as f64;
    let band = u8::from(below >= 0.5) + u8::from(below >= 0.85);
    if band == 2 {
        STRONG
    } else {
        band * 2 + u8::from(draw_strength(hole, board) >= 8)
    }
}

/// One tabled shove of a settled hand.
pub struct Tabled {
    pub seat: u8,
    /// 0 = flop, 1 = turn.
    pub street: usize,
    /// The shove went over a wager instead of opening the betting.
    pub raise: bool,
    pub class: u8,
}

/// Every flop or turn all-in of `result` that raised the wager with exactly
/// one opponent left in the hand, was its player's last action and was
/// tabled at a showdown with another hand. `streets` holds every street of
/// the hand in order and `dealt` the number of players dealt in.
pub fn tabled(
    streets: &[(Street, Vec<engine::StreetActionFact>)],
    dealt: usize,
    result: &engine::game::HandResult,
    seat_of: impl Fn(engine::PlayerId) -> Option<u8>,
    tabled_seats: &std::collections::HashSet<u8>,
) -> Vec<Tabled> {
    let mut out = Vec::new();
    if result.showdown.len() < 2 || result.board.count() != 5 {
        return out;
    }
    let mut folded = 0usize;
    for (index, (street, facts)) in streets.iter().enumerate() {
        for (i, fact) in facts.iter().enumerate() {
            if fact.action == PlayerAction::Fold {
                folded += 1;
                continue;
            }
            let Some(street_index) = street_index(*street) else {
                continue;
            };
            if !fact.increased_bet
                || fact.stack_after != Chips::ZERO
                || dealt.saturating_sub(folded) != 2
            {
                continue;
            }
            let acted_later = facts[i + 1..]
                .iter()
                .chain(streets[index + 1..].iter().flat_map(|(_, f)| f.iter()))
                .any(|f| f.player_id == fact.player_id);
            let Some(seat) = seat_of(fact.player_id) else {
                continue;
            };
            let Some(entry) = result
                .showdown
                .iter()
                .find(|e| e.player_id == fact.player_id)
            else {
                continue;
            };
            if acted_later || !tabled_seats.contains(&seat) {
                continue;
            }
            let board = BoardCards {
                flop: result.board.flop,
                turn: (street_index == 1).then_some(result.board.turn).flatten(),
                river: None,
            };
            out.push(Tabled {
                seat,
                street: street_index,
                raise: fact.to_call_before != Chips::ZERO,
                class: class(entry.hole_cards, &board),
            });
        }
    }
    out
}

/// Record one tabled shove in a hand's observations.
pub fn observe(stats: &mut OpponentStats, tabled: &Tabled) {
    if let Some(read) = stats
        .called_shoves
        .get_or_insert_with(Default::default)
        .get_mut(tabled.street)
        .and_then(|row| row.get_mut(usize::from(tabled.raise)))
    {
        read.observe(tabled.class);
    }
}

/// Virtual showdowns at the population's shares a player's own are weighed
/// against. Predicting each prod heads-up shove (2026-12-01..11) from its
/// player's earlier tabled ones in the same situation, 10 to 20 virtual
/// showdowns beat the population bands alone and 6 or fewer did worse than
/// them: most of the spread between players in a sample this size is chance.
/// Shoves in other situations (the other street, multiway, opening against
/// going over a wager) made the prediction worse at any weight.
const PRIOR_WEIGHT: f64 = 15.0;

/// Shares of a shove range by class, in the layout of [`all_in`]'s floors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bands {
    /// Below the median holding.
    pub air: f64,
    /// Between the median and the 85th percentile.
    pub mid: f64,
    /// Strong-draw part of each of the two.
    pub draws: [f64; 2],
}

/// `prior` (the population bands of the shove faced) moved to what `stats`'
/// player tabled after called shoves on `street`, `raise` = over a wager.
/// Unchanged without a tabled shove on this street.
pub(super) fn bands(
    stats: Option<&OpponentStats>,
    street: Street,
    raise: bool,
    prior: Bands,
) -> Bands {
    let Some(reads) = stats
        .and_then(|s| s.called_shoves)
        .zip(street_index(street))
        .map(|(reads, street)| reads[street])
    else {
        return prior;
    };
    let counts = reads[usize::from(raise)].counts();
    let n: f64 = counts.iter().sum();
    if n <= 0.0 {
        return prior;
    }
    let total = n + PRIOR_WEIGHT;
    let band = |b: usize, share: f64| {
        let (plain, drawn) = (counts[2 * b], counts[2 * b + 1]);
        let virtual_band = PRIOR_WEIGHT * share;
        let all = plain + drawn + virtual_band;
        let draws = if all > 0.0 {
            (drawn + virtual_band * prior.draws[b]) / all
        } else {
            prior.draws[b]
        };
        (all / total, draws)
    };
    let (air, air_draws) = band(0, prior.air);
    let (mid, mid_draws) = band(1, prior.mid);
    Bands {
        air,
        mid,
        draws: [air_draws, mid_draws],
    }
}

/// How much of a negative line pressure still applies beside a tabled read
/// of `stats`' player on `street`: both come from the same called shoves,
/// and the read replaces the pressure as its showdowns add up.
pub(super) fn pressure_left(stats: Option<&OpponentStats>, street: Street, raise: bool) -> f64 {
    let n = stats
        .and_then(|s| s.called_shoves)
        .zip(street_index(street))
        .map_or(0.0, |(reads, street)| {
            f64::from(reads[street][usize::from(raise)].seen)
        });
    PRIOR_WEIGHT / (PRIOR_WEIGHT + n)
}
