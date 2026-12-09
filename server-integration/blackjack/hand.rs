use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Config {
    pub ante: u64,
    pub split: bool,
    /// 抢庄: every hand opens with each seat choosing 做庄 or 不做庄; a funded
    /// volunteer deals the hand as the banker, otherwise the house deals.
    /// Rooms checkpointed before this option existed restore as house-banked.
    #[serde(default)]
    pub grab: bool,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Move {
    Hit,
    Stand,
    Double,
    Split,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Player {
    pub seat: usize,
    pub stack: u64,
    #[serde(flatten)]
    pub first: Holding,
    pub second: Option<Holding>,
    pub last_action: u32,
}
impl Player {
    pub fn hands(&self) -> impl Iterator<Item = &Holding> {
        std::iter::once(&self.first).chain(&self.second)
    }
    pub fn active(&self) -> Option<&Holding> {
        self.hands().find(|h| !h.done)
    }
    pub fn stake(&self) -> u64 {
        self.hands().map(|h| h.bet).sum()
    }
    pub fn delta(&self) -> i64 {
        self.hands().map(|h| h.delta).sum()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Holding {
    pub cards: Vec<u8>,
    pub bet: u64,
    pub done: bool,
    pub delta: i64,
}
/// 抢庄's opening decision: who will bank this hand. No card is dealt yet.
#[derive(Clone, Serialize, Deserialize)]
pub struct Bidding {
    pub seats: Vec<(usize, u64)>,
    /// Each decided seat: `true` = 做庄.
    pub bids: std::collections::BTreeMap<usize, bool>,
    /// Random tie-break among volunteers, fixed before anyone decides.
    pub order: Vec<usize>,
}
/// The seat banking this hand: it holds the dealer cards and settles every
/// player's result zero-sum.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Bank {
    pub seat: usize,
    pub stack: u64,
    pub delta: i64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Hand {
    /// Set while 抢庄 decides the banker; the cards are dealt after it.
    pub bidding: Option<Bidding>,
    /// A player banker (抢庄); `None` = the house deals.
    pub bank: Option<Bank>,
    /// The `seq` at which the cards were dealt (0 without 抢庄).
    #[serde(default)]
    pub dealt_seq: u32,
    pub proof_positions: std::collections::BTreeMap<usize, Vec<usize>>,
    pub dealer_positions: Vec<usize>,
    pub players: Vec<Player>,
    pub dealer: Vec<u8>,
    split: bool,
    /// Read only while dealing or bidding; a hand checkpointed before 抢庄
    /// was already dealt, so its missing value is never used.
    #[serde(default)]
    ante: u64,
    deck: Vec<u8>,
    pub seq: u32,
    pub finished: bool,
}
pub fn score(cards: &[u8]) -> u8 {
    let mut n: u16 = cards
        .iter()
        .map(|c| {
            if c % 13 == 0 {
                11
            } else {
                (c % 13 + 1).min(10) as u16
            }
        })
        .sum();
    for _ in cards.iter().filter(|c| **c % 13 == 0) {
        if n > 21 {
            n -= 10;
        }
    }
    n as u8
}
impl Hand {
    pub fn new(
        cfg: Config,
        seats: &[(usize, u64)],
        deck: Vec<u8>,
        order: Vec<usize>,
    ) -> Result<Self, &'static str> {
        if seats.is_empty()
            || seats.len() > 6
            || cfg.ante == 0
            || seats.iter().any(|(_, s)| *s < cfg.ante)
            || deck.len() != 52
        {
            return Err("invalid_deal");
        }
        let mut seen = [false; 52];
        for &c in &deck {
            if c > 51 || seen[c as usize] {
                return Err("invalid_deck");
            }
            seen[c as usize] = true;
        }
        let mut h = Self {
            bidding: None,
            bank: None,
            dealt_seq: 0,
            split: cfg.split,
            proof_positions: Default::default(),
            dealer_positions: vec![],
            players: vec![],
            dealer: vec![],
            deck,
            seq: 0,
            finished: false,
            ante: cfg.ante,
        };
        if !cfg.grab || seats.len() < 2 {
            h.deal_cards(seats);
            return Ok(h);
        }
        let mut sorted_order = order.clone();
        sorted_order.sort_unstable();
        let mut sorted_seats: Vec<usize> = seats.iter().map(|s| s.0).collect();
        sorted_seats.sort_unstable();
        if sorted_order != sorted_seats {
            return Err("invalid_deal");
        }
        h.bidding = Some(Bidding {
            seats: seats.to_vec(),
            bids: Default::default(),
            order,
        });
        // A seat that cannot fund the bank has only 不做庄.
        let unfunded: Vec<usize> = seats
            .iter()
            .map(|s| s.0)
            .filter(|s| !h.can_bank(*s))
            .collect();
        if let Some(b) = h.bidding.as_mut() {
            for s in unfunded {
                b.bids.insert(s, false);
            }
        }
        h.resolve_if_decided();
        Ok(h)
    }
    /// Deals two cards to each seat and the dealer, in seat order.
    fn deal_cards(&mut self, seats: &[(usize, u64)]) {
        let deck = &mut self.deck;
        self.proof_positions = seats
            .iter()
            .enumerate()
            .map(|(i, (seat, _))| (*seat, vec![51 - 2 * i, 50 - 2 * i]))
            .collect();
        self.players = seats
            .iter()
            .map(|&(seat, stack)| Player {
                seat,
                stack,
                last_action: 0,
                second: None,
                first: Holding {
                    cards: vec![deck.pop().unwrap(), deck.pop().unwrap()],
                    bet: self.ante,
                    done: false,
                    delta: 0,
                },
            })
            .collect();
        self.dealer_positions = vec![deck.len() - 1, deck.len() - 2];
        self.dealer = vec![deck.pop().unwrap(), deck.pop().unwrap()];
        self.dealt_seq = self.seq;
        let dealer_natural = score(&self.dealer) == 21;
        for p in &mut self.players {
            p.first.done = score(&p.first.cards) == 21 || dealer_natural;
        }
        self.settle_if_done();
    }
    /// The most one player can win from the bank: split, then double both.
    fn max_win_antes(&self) -> u64 {
        if self.split {
            4
        } else {
            2
        }
    }
    /// Whether the seat can bank this hand: it covers every other dealt
    /// seat's largest possible win.
    pub fn can_bank(&self, seat: usize) -> bool {
        let Some(b) = &self.bidding else {
            return false;
        };
        let others = b.seats.len().saturating_sub(1) as u64;
        b.seats.iter().any(|(s, stack)| {
            *s == seat
                && others > 0
                && *stack
                    >= self
                        .ante
                        .saturating_mul(self.max_win_antes())
                        .saturating_mul(others)
        })
    }
    /// The seat still owes its 做庄/不做庄 decision.
    pub fn needs_bid(&self, seat: usize) -> bool {
        self.bidding
            .as_ref()
            .is_some_and(|b| b.seats.iter().any(|s| s.0 == seat) && !b.bids.contains_key(&seat))
    }
    pub fn bid(&mut self, seat: usize, bank: bool) -> Result<(), String> {
        if !self.needs_bid(seat) {
            return Err("already_acted".into());
        }
        if bank && !self.can_bank(seat) {
            return Err("insufficient_chips".into());
        }
        if let Some(b) = self.bidding.as_mut() {
            b.bids.insert(seat, bank);
        }
        self.seq += 1;
        self.resolve_if_decided();
        Ok(())
    }
    /// Every seat decided: the first volunteer in the random order banks
    /// and the cards are dealt; with no volunteer the house deals.
    fn resolve_if_decided(&mut self) {
        let Some(b) = self
            .bidding
            .take_if(|b| b.seats.iter().all(|s| b.bids.contains_key(&s.0)))
        else {
            return;
        };
        let banker = b
            .order
            .iter()
            .copied()
            .find(|s| b.bids.get(s) == Some(&true));
        let seats: Vec<(usize, u64)> = match banker {
            Some(seat) => {
                let stack = b.seats.iter().find(|s| s.0 == seat).map_or(0, |s| s.1);
                self.bank = Some(Bank {
                    seat,
                    stack,
                    delta: 0,
                });
                b.seats.iter().copied().filter(|s| s.0 != seat).collect()
            }
            None => b.seats,
        };
        self.deal_cards(&seats);
    }
    pub fn turn(&self) -> Option<usize> {
        self.players
            .iter()
            .find(|p| p.active().is_some())
            .map(|p| p.seat)
    }
    pub fn can_double(&self, seat: usize) -> bool {
        self.players
            .iter()
            .find(|p| p.seat == seat)
            .is_some_and(|p| {
                p.active()
                    .is_some_and(|hand| hand.cards.len() == 2 && p.stack - p.stake() >= hand.bet)
            })
    }

    pub fn can_split(&self, seat: usize) -> bool {
        self.split
            && self.deck.len() >= 2
            && self.can_double(seat)
            && self
                .players
                .iter()
                .find(|p| p.seat == seat)
                .is_some_and(|p| {
                    p.second.is_none() && p.first.cards[0] % 13 == p.first.cards[1] % 13
                })
    }

    pub fn act(&mut self, seat: usize, m: Move) -> Result<(), String> {
        if self.finished || self.turn() != Some(seat) {
            return Err("not_your_turn".into());
        }
        if matches!(m, Move::Double) && !self.can_double(seat) {
            return Err("invalid_double".into());
        }
        if matches!(m, Move::Split) && !self.can_split(seat) {
            return Err("invalid_split".into());
        }
        let p = self.players.iter_mut().find(|p| p.seat == seat).unwrap();
        let h = if p.first.done {
            p.second.as_mut().unwrap()
        } else {
            &mut p.first
        };
        match m {
            Move::Split => {
                let second = h.cards.pop().unwrap();
                let aces = second % 13 == 0;
                let positions = self.proof_positions.entry(seat).or_default();
                let next = self.deck.pop().unwrap();
                positions.push(self.deck.len());
                h.cards.push(next);
                h.done = aces || score(&h.cards) == 21;
                let next = self.deck.pop().unwrap();
                positions.push(self.deck.len());
                let cards = vec![second, next];
                let bet = h.bet;
                p.second = Some(Holding {
                    done: aces || score(&cards) == 21,
                    cards,
                    bet,
                    delta: 0,
                });
            }
            Move::Stand => h.done = true,
            Move::Hit | Move::Double => {
                let c = self.deck.pop().ok_or("empty_deck")?;
                h.cards.push(c);
                self.proof_positions
                    .entry(seat)
                    .or_default()
                    .push(self.deck.len());
                if matches!(m, Move::Double) {
                    h.bet *= 2;
                    h.done = true;
                }
                h.done |= score(&h.cards) >= 21;
            }
        }
        p.last_action = self.seq + 1;
        self.seq += 1;
        self.settle_if_done();
        Ok(())
    }
    /// Standard dealer play, the same for the house and a player banker: no
    /// choice, draw to 16 and stand on all 17s. The dealer draws only while a
    /// hand is still undecided, i.e. neither bust nor an opening blackjack.
    fn settle_if_done(&mut self) {
        if self.bidding.is_some() || self.turn().is_some() {
            return;
        }
        let undecided = self.players.iter().any(|p| {
            let original = p.second.is_none();
            p.hands().any(|h| {
                let n = score(&h.cards);
                n < 21 || (n == 21 && !(original && h.cards.len() == 2))
            })
        });
        if undecided {
            while score(&self.dealer) < 17 {
                let Some(c) = self.deck.pop() else { break };
                self.dealer.push(c);
                self.dealer_positions.push(self.deck.len());
            }
        }
        let d = score(&self.dealer);
        let natural = d == 21 && self.dealer.len() == 2;
        for p in &mut self.players {
            let original = p.second.is_none();
            for p in std::iter::once(&mut p.first).chain(&mut p.second) {
                let n = score(&p.cards);
                let b = p.bet as i64;
                p.delta = if n > 21 {
                    -b
                } else if original && n == 21 && p.cards.len() == 2 {
                    if natural {
                        0
                    } else {
                        b * 3 / 2
                    }
                } else if natural {
                    -b
                } else if d > 21 || n > d {
                    b
                } else if n == d {
                    0
                } else {
                    -b
                };
            }
        }
        // The banker takes the other side of every player's result.
        let total: i64 = self.players.iter().map(Player::delta).sum();
        if let Some(bank) = self.bank.as_mut() {
            bank.delta = -total;
        }
        self.finished = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deal(split: bool, stack: u64, planned: &[u8]) -> Hand {
        let deck = (0..52)
            .filter(|c| !planned.contains(c))
            .chain(planned.iter().rev().copied())
            .collect();
        Hand::new(
            Config {
                ante: 10,
                split,
                grab: false,
            },
            &[(0, stack)],
            deck,
            vec![0],
        )
        .unwrap()
    }

    #[test]
    fn blackjack_split_requires_enabled_funded_opening_pair() {
        for mut hand in [
            deal(false, 100, &[7, 20, 9, 8]),
            deal(true, 19, &[7, 20, 9, 8]),
            deal(true, 100, &[9, 10, 8, 7]),
        ] {
            assert!(hand.act(0, Move::Split).is_err());
            assert_eq!(hand.seq, 0);
            assert_eq!(hand.players[0].stake(), 10);
        }
    }

    #[test]
    fn blackjack_split_plays_both_hands_reserving_all_stakes() {
        let mut h = deal(true, 30, &[7, 20, 9, 8, 2, 3, 22]);
        h.act(0, Move::Split).unwrap();
        assert!(!h.can_split(0));
        h.act(0, Move::Double).unwrap();
        assert_eq!(h.players[0].active().unwrap().cards, [20, 3]);
        assert!(!h.can_double(0));
        h.act(0, Move::Stand).unwrap();
        assert!(h.finished);
        let p = &h.players[0];
        assert_eq!((p.first.delta, p.second.as_ref().unwrap().delta), (20, -10));
        assert_eq!((p.stake(), p.delta()), (30, 10));
        assert_eq!(h.proof_positions[&0], [51, 50, 47, 46, 45]);
    }

    #[test]
    fn blackjack_split_aces_draw_once_and_pay_even_money() {
        let mut h = deal(true, 20, &[0, 13, 9, 8, 10, 7]);
        h.act(0, Move::Split).unwrap();
        assert!(h.finished);
        assert_eq!(h.players[0].first.delta, 10);
        assert_eq!(h.players[0].delta(), 10);
        let h = deal(true, 20, &[0, 10, 9, 8]);
        assert_eq!(h.players[0].delta(), 15);
    }
}
