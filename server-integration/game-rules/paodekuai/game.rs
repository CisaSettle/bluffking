use super::rules::{self, Kind, Pattern, Turn, FIRST_CARD};
use crate::ddz::rules::Card;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const SEATS: usize = 3;
const HAND_SIZE: usize = 16;

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Action {
    Play {
        cards: Vec<Card>,
    },
    Pass,
    /// Turn auto-play (托管) on. Any seat may toggle it at any time.
    Auto,
    /// Turn auto-play off.
    Resume,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Play {
    pub seat: usize,
    pub cards: Vec<Card>,
    pub pattern: Pattern,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct RoundResult {
    pub winner: usize,
    pub remaining: [usize; SEATS],
    pub bombs: [i32; SEATS],
    pub delta: [i32; SEATS],
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Match {
    pub id: Uuid,
    pub revision: u64,
    pub limit: usize,
    pub results: Vec<RoundResult>,
    pub turn: usize,
    pub hands: [Vec<Card>; SEATS],
    pub last: Option<Play>,
    pub passed: Option<usize>,
    /// Earlier plays in this trick. The active play is stored in `last`.
    #[serde(skip_serializing_if = "Option::is_none")]
    prior_plays: Option<[Option<Play>; SEATS]>,
    pub opening: bool,
    pub bombs: [i32; SEATS],
    pub auto: [bool; SEATS],
    pub between_rounds: bool,
    pub abandoned: bool,
    /// The private hand that changed in the current ordinary action.
    changed_hand: Option<usize>,
    /// The prior actor's hint must be cleared even if they passed.
    previous_turn: Option<usize>,
    /// Shared by the deadline, private hint and automatic play for this turn.
    #[serde(skip)]
    suggestion: std::sync::OnceLock<Option<Vec<Card>>>,
}

impl Match {
    pub fn new(limit: usize) -> Self {
        let mut m = Self {
            id: Uuid::new_v4(),
            revision: 0,
            limit,
            results: Vec::new(),
            turn: 0,
            hands: Default::default(),
            last: None,
            passed: None,
            prior_plays: None,
            opening: true,
            bombs: [0; SEATS],
            auto: [false; SEATS],
            between_rounds: false,
            abandoned: false,
            changed_hand: None,
            previous_turn: None,
            suggestion: Default::default(),
        };
        m.deal();
        m
    }

    pub fn deal(&mut self) {
        self.suggestion.take();
        let mut deck: Vec<_> = rules::deck().collect();
        deck.shuffle(&mut rand::rngs::OsRng);
        self.hands = std::array::from_fn(|seat| {
            let mut hand = deck[seat * HAND_SIZE..(seat + 1) * HAND_SIZE].to_vec();
            hand.sort_unstable();
            hand
        });
        self.opening = self.results.is_empty();
        self.turn = self.results.last().map_or_else(
            || {
                self.hands
                    .iter()
                    .position(|hand| hand.contains(&FIRST_CARD))
                    .unwrap()
            },
            |result| result.winner,
        );
        self.last = None;
        self.passed = None;
        self.prior_plays = None;
        self.bombs = [0; SEATS];
        self.between_rounds = false;
        self.changed_hand = None;
        self.previous_turn = None;
        self.revision += 1;
    }

    pub fn finished(&self) -> bool {
        self.abandoned || self.results.len() == self.limit
    }

    pub fn counts(&self) -> [usize; SEATS] {
        self.hands.each_ref().map(Vec::len)
    }

    pub fn remaining_ranks(&self) -> [u8; 13] {
        // The whole 48-card deck was dealt, so these totals equal the
        // original deck minus the public plays, pooled across all seats.
        let mut counts = [0; 13];
        for card in self.hands.iter().flatten() {
            counts[usize::from(card.0 >> 2)] += 1;
        }
        counts
    }

    pub fn table_plays(&self) -> [Option<&Play>; SEATS] {
        std::array::from_fn(|seat| {
            self.last
                .as_ref()
                .filter(|play| play.seat == seat)
                .or_else(|| self.prior_plays.as_ref()?.get(seat)?.as_ref())
        })
    }

    pub fn totals(&self) -> [i32; SEATS] {
        std::array::from_fn(|seat| self.results.iter().map(|result| result.delta[seat]).sum())
    }

    pub fn winners(&self) -> Vec<usize> {
        if self.abandoned || !self.finished() {
            return Vec::new();
        }
        let totals = self.totals();
        let high = totals.iter().max().unwrap();
        (0..SEATS).filter(|&seat| totals[seat] == *high).collect()
    }

    fn decision(&self) -> Turn<'_> {
        Turn {
            hand: &self.hands[self.turn],
            target: self.last.as_ref().map(|play| play.pattern),
            opening: self.opening,
            next_single: self.hands[next(self.turn)].len() == 1,
        }
    }

    fn suggestion(&self) -> Option<&[Card]> {
        self.suggestion
            .get_or_init(|| self.decision().suggestion())
            .as_deref()
    }

    pub fn must_pass(&self) -> bool {
        !self.finished()
            && !self.between_rounds
            && self.last.is_some()
            && self.suggestion().is_none()
    }

    pub fn hint(&self, seat: usize) -> Option<&[Card]> {
        (!self.finished() && !self.between_rounds && self.turn == seat && !self.auto[seat])
            .then(|| self.suggestion())
            .flatten()
    }

    pub fn hand_changed(&self, seat: usize) -> bool {
        self.changed_hand == Some(seat)
    }

    pub fn hint_changed(&self, seat: usize) -> bool {
        self.turn == seat || self.previous_turn == Some(seat)
    }

    pub fn apply(&mut self, seat: usize, action: Action) -> Result<(), &'static str> {
        if self.finished() {
            return Err("match_over");
        }
        match action {
            Action::Auto | Action::Resume => {
                let on = matches!(action, Action::Auto);
                if self.auto[seat] == on {
                    return Err(if on { "auto_play" } else { "not_available" });
                }
                self.auto[seat] = on;
                if on && !self.between_rounds && self.turn == seat {
                    // Taking auto-play on your own turn plays at once, so
                    // toggling cannot hold the turn clock.
                    if self.play_for_turn().is_ok() {
                        return Ok(());
                    }
                }
                self.changed_hand = None;
                self.previous_turn = None;
                self.revision += 1;
                return Ok(());
            }
            Action::Play { .. } | Action::Pass => {}
        }
        if self.between_rounds {
            return Err("round_over");
        }
        if seat != self.turn {
            return Err("not_your_turn");
        }
        if self.auto[seat] {
            return Err("auto_play");
        }
        self.act(action)
    }

    /// Whether `action` by `seat` leaves the running turn clock untouched:
    /// toggling auto-play outside your own live turn.
    pub fn keeps_clock(&self, seat: usize, action: &Action) -> bool {
        matches!(action, Action::Auto | Action::Resume)
            && (self.between_rounds || self.turn != seat)
    }

    pub fn automatic(&mut self, timed_out: bool) {
        if self.finished() {
            return;
        }
        if self.between_rounds {
            self.deal();
            return;
        }
        let seat = self.turn;
        if self.play_for_turn().is_ok() && timed_out {
            self.auto[seat] = true;
        }
    }

    fn play_for_turn(&mut self) -> Result<(), &'static str> {
        let action = self
            .suggestion()
            .map_or(Action::Pass, |cards| Action::Play {
                cards: cards.to_vec(),
            });
        self.act(action)
    }

    fn act(&mut self, action: Action) -> Result<(), &'static str> {
        let seat = self.turn;
        let changed_hand = match action {
            Action::Play { mut cards } => {
                let pattern = self.decision().check(&cards)?;
                cards.sort_unstable();
                self.hands[seat].retain(|card| cards.binary_search(card).is_err());
                self.opening = false;
                self.passed = None;
                let previous = self.last.replace(Play {
                    seat,
                    cards,
                    pattern,
                });
                if let Some(previous) = previous {
                    let previous_seat = previous.seat;
                    self.prior_plays.get_or_insert_with(Default::default)[previous_seat] =
                        Some(previous);
                }
                if pattern.kind == Kind::Bomb {
                    for (i, score) in self.bombs.iter_mut().enumerate() {
                        *score += if i == seat { 10 } else { -5 };
                    }
                }
                if self.hands[seat].is_empty() {
                    self.finish_round(seat);
                }
                Some(seat)
            }
            Action::Pass => {
                if self.last.is_none() {
                    return Err("must_play");
                }
                if self.passed.is_some() {
                    self.last = None;
                    self.prior_plays = None;
                }
                self.passed = Some(seat);
                None
            }
            Action::Auto | Action::Resume => return Err("not_available"),
        };
        self.suggestion.take();
        self.changed_hand = changed_hand;
        self.previous_turn = Some(seat);
        self.revision += 1;
        if !self.between_rounds && !self.finished() {
            self.turn = next(seat);
        }
        Ok(())
    }

    fn finish_round(&mut self, winner: usize) {
        let remaining = self.counts();
        let penalties = remaining.map(|left| {
            if left == HAND_SIZE {
                -32
            } else {
                -(left as i32)
            }
        });
        let mut delta = std::array::from_fn(|seat| self.bombs[seat] + penalties[seat]);
        delta[winner] -= penalties.iter().sum::<i32>();
        self.results.push(RoundResult {
            winner,
            remaining,
            bombs: self.bombs,
            delta,
        });
        self.between_rounds = self.results.len() < self.limit;
    }

    pub fn valid(&self, limit: usize) -> bool {
        if self.limit != limit
            || self.turn >= SEATS
            || self.results.len() > limit
            || self.results.iter().any(|row| row.winner >= SEATS)
            || self.last.as_ref().is_some_and(|play| {
                play.seat >= SEATS || play.cards.iter().any(|&c| !rules::in_deck(c))
            })
            || self.prior_plays.as_ref().is_some_and(|plays| {
                self.last.is_none()
                    || plays.iter().enumerate().any(|(seat, play)| {
                        play.as_ref().is_some_and(|play| {
                            play.seat != seat
                                || play.cards.is_empty()
                                || play.cards.len() > HAND_SIZE
                                || play.cards.iter().any(|&card| !rules::in_deck(card))
                        })
                    })
            })
            || self.passed.is_some_and(|seat| seat >= SEATS)
            || self.between_rounds && (self.results.is_empty() || self.finished())
        {
            return false;
        }
        let mut seen = 0u64;
        for hand in &self.hands {
            if hand.len() > HAND_SIZE || hand.windows(2).any(|pair| pair[0] >= pair[1]) {
                return false;
            }
            for &card in hand {
                if !rules::in_deck(card) || seen & (1 << card.0) != 0 {
                    return false;
                }
                seen |= 1 << card.0;
            }
        }
        if self.opening {
            return self.results.is_empty()
                && self.hands[self.turn].contains(&FIRST_CARD)
                && self.counts() == [HAND_SIZE; SEATS]
                && self.last.is_none();
        }
        self.finished() || self.between_rounds || self.hands.iter().all(|hand| !hand.is_empty())
    }
}

/// Play runs counter-clockwise: seat `n` passes the turn to seat `n - 1`.
fn next(seat: usize) -> usize {
    (seat + SEATS - 1) % SEATS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_match_progresses_and_preserves_zero_sum_scores() {
        for limit in [4, 8] {
            let mut m = Match::new(limit);
            assert_eq!(m.counts(), [16; SEATS]);
            assert!(m.hands[m.turn].contains(&FIRST_CARD));
            assert_eq!(m.apply(m.turn, Action::Pass), Err("must_play"));
            let timed_out = m.turn;
            m.automatic(true);
            assert!(m.auto[timed_out]);
            assert!(m.last.as_ref().unwrap().cards.contains(&FIRST_CARD));
            for _ in 0..1000 {
                if m.finished() {
                    break;
                }
                let revision = m.revision;
                if m.between_rounds {
                    let winner = m.results.last().unwrap().winner;
                    assert!(m.results.last().unwrap().delta.iter().sum::<i32>() == 0);
                    if m.auto[timed_out] {
                        m.apply(timed_out, Action::Resume).unwrap();
                        assert!(!m.auto[timed_out]);
                    }
                    m.automatic(false);
                    assert_eq!(m.turn, winner);
                    assert!(!m.opening);
                    assert_eq!(m.counts(), [16; SEATS]);
                } else {
                    m.automatic(false);
                }
                assert!(m.revision > revision, "stalled at revision {revision}");
                assert!(m.valid(limit));
            }
            assert_eq!(m.results.len(), limit);
            let totals = m.totals();
            assert_eq!(totals.iter().sum::<i32>(), 0);
            assert_eq!(
                m.winners(),
                (0..SEATS)
                    .filter(|&i| totals[i] == *totals.iter().max().unwrap())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn bomb_rewards_each_time_and_an_unplayed_hand_pays_double() {
        let mut m = Match::new(4);
        let bomb = vec![Card(4), Card(5), Card(6), Card(7)];
        m.opening = false;
        m.turn = 0;
        m.hands[0] = bomb.clone();
        m.hands[1] = vec![Card(0)];
        m.hands[2] = rules::deck().filter(|c| c.0 >= 8).take(16).collect();
        m.apply(0, Action::Play { cards: bomb }).unwrap();
        assert_eq!(m.results[0].bombs, [10, -5, -5]);
        assert_eq!(m.results[0].remaining, [0, 1, 16]);
        assert_eq!(m.results[0].delta, [43, -6, -37]);
        assert_eq!(m.totals(), [43, -6, -37]);
    }
}
