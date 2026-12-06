//! Ordinary Bull ranks. A is low for both points and highest-card comparison.
use serde::{Deserialize, Serialize};

pub use crate::banker::card::Card;

/// Tens and faces count ten.
pub fn points(card: Card) -> u8 {
    card.rank.min(10)
}
/// Highest-card order: rank, then spades over hearts over clubs over diamonds.
fn card_key(card: Card) -> (u8, u8) {
    (card.rank, 3 - card.suit)
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Value {
    pub bull: u8,
    pub triple: Option<[usize; 3]>,
    pub highest: Card,
}
impl Value {
    pub fn key(self) -> (u8, (u8, u8)) {
        (self.bull, card_key(self.highest))
    }
}
pub fn evaluate(cards: &[Card; 5]) -> Value {
    let special = if cards.iter().all(|c| c.rank < 5)
        && cards.iter().map(|c| u16::from(c.rank)).sum::<u16>() <= 10
    {
        13
    } else if cards.iter().all(|c| c.rank >= 11) {
        12
    } else {
        // Four equal ranks must occupy at least one of these disjoint pairs.
        let rank = if cards[0].rank == cards[1].rank {
            cards[0].rank
        } else if cards[2].rank == cards[3].rank {
            cards[2].rank
        } else {
            return evaluate_ordinary(cards);
        };
        let group = cards.iter().copied().filter(|c| c.rank == rank);
        if group.clone().count() == 4 {
            return Value {
                bull: 11,
                triple: None,
                highest: group
                    .max_by_key(|c| card_key(*c))
                    .expect("four matching cards"),
            };
        }
        return evaluate_ordinary(cards);
    };
    Value {
        bull: special,
        triple: None,
        highest: *cards
            .iter()
            .max_by_key(|c| card_key(**c))
            .expect("five cards"),
    }
}
pub fn evaluate_ordinary(cards: &[Card; 5]) -> Value {
    let points = cards.map(points);
    let mut triple = None;
    'outer: for a in 0..3 {
        for b in a + 1..4 {
            for c in b + 1..5 {
                if (points[a] + points[b] + points[c]).is_multiple_of(10) {
                    triple = Some([a, b, c]);
                    break 'outer;
                }
            }
        }
    }
    let rem = points.iter().sum::<u8>() % 10;
    Value {
        bull: if triple.is_none() {
            0
        } else if rem == 0 {
            10
        } else {
            rem
        },
        triple,
        highest: *cards
            .iter()
            .max_by_key(|c| card_key(**c))
            .expect("five cards"),
    }
}
