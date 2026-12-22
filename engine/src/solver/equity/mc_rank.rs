//! Complete seven-card comparisons inside the coach's Monte Carlo loop.
//! Each suit occupies 13 consecutive bits, deuce through ace. The caller
//! validates the known cards and draws without replacement before ranking.

use super::{card_index, BoardCards, HandRank, HoleCards, SimulationBoard};

#[derive(Clone, Copy)]
pub(super) struct Board(u64);

impl SimulationBoard for Board {
    const PACKED_FIVE: bool = true;

    #[inline]
    fn from_board(board: &BoardCards) -> Self {
        debug_assert_eq!(board.count(), 5);
        Self(
            board
                .iter()
                .fold(0, |mask, card| mask | (1 << card_index(card))),
        )
    }

    #[inline]
    fn rank(self, hole: &HoleCards) -> HandRank {
        rank_seven(self.0 | (1 << card_index(hole.card1)) | (1 << card_index(hole.card2)))
    }
}

const STRAIGHT: u32 = 1 << 13;
const RANK_MASK: u32 = STRAIGHT - 1;

// For each set of ranks: zero below five distinct ranks, the canonical
// straight strength with a flag, or the best five rank bits. A suited set
// uses exactly the same table to detect flushes and straight flushes.
static BEST: [u16; 8192] = {
    let mut table = [0; 8192];
    let mut ranks = 0u32;
    while ranks <= RANK_MASK {
        if ranks.count_ones() >= 5 {
            let adjacent = ranks & (ranks >> 1);
            let starts = adjacent & (adjacent >> 2) & (ranks >> 4);
            let best = if starts != 0 {
                // Six high has strength 1, ace high has strength 9.
                STRAIGHT | (u32::BITS - starts.leading_zeros())
            } else if ranks & 0x100f == 0x100f {
                STRAIGHT // wheel, strength 0
            } else {
                let mut high = ranks;
                while high.count_ones() > 5 {
                    high &= high - 1;
                }
                high
            };
            table[ranks as usize] = best as u16;
        }
        ranks += 1;
    }
    table
};

#[inline]
fn highest(ranks: u32) -> u32 {
    1 << ranks.ilog2()
}

#[inline]
fn rank_seven(cards: u64) -> HandRank {
    debug_assert_eq!(cards.count_ones(), 7);
    let suit = |shift: u32| ((cards >> shift) as u32) & RANK_MASK;
    let (a, b, c, d) = (suit(0), suit(13), suit(26), suit(39));
    let best = |mask: u32| u32::from(BEST[mask as usize]);

    // With seven cards at most one suit has five ranks. A flush cannot
    // coexist with a full house or quads.
    let flush = best(a) | best(b) | best(c) | best(d);
    if flush != 0 {
        return if flush & STRAIGHT != 0 {
            HandRank::StraightFlush(flush & RANK_MASK)
        } else {
            HandRank::Flush(flush)
        };
    }

    let (ab, cd) = (a | b, c | d);
    let all = ab | cd;
    let high = best(all);
    // Quads and full houses allow at most four distinct ranks in seven cards.
    if high & STRAIGHT != 0 {
        return HandRank::Straight(high & RANK_MASK);
    }
    let (both_ab, both_cd) = (a & b, c & d);
    let pairs = both_ab | both_cd | (ab & cd);
    if pairs == 0 {
        return HandRank::HighCard(high);
    }
    let trips = (both_ab & cd) | (both_cd & ab);
    if trips != 0 {
        let quads = both_ab & both_cd;
        if quads != 0 {
            return HandRank::FourOfAKind((quads << 13) | highest(all ^ quads));
        }
        let set = highest(trips);
        // A second trip is eligible for the pair of a full house.
        let rest = pairs ^ set;
        if rest != 0 {
            return HandRank::FullHouse((set << 13) | highest(rest));
        }
    } else if pairs.count_ones() >= 2 {
        let top_two = if pairs.count_ones() == 3 {
            pairs & (pairs - 1)
        } else {
            pairs
        };
        // Either the third pair or a singleton can supply the kicker.
        return HandRank::TwoPair((top_two << 13) | highest(all ^ top_two));
    }
    // A lone pair leaves five unique kickers and a lone trip leaves four.
    // In both cases dropping the lowest two gives the best five cards.
    let kickers = all ^ pairs;
    let rest = kickers & (kickers - 1);
    let strength = (pairs << 13) | (rest & (rest - 1));
    if trips != 0 {
        HandRank::ThreeOfAKind(strength)
    } else {
        HandRank::OnePair(strength)
    }
}

/// Compare seven-card hands with a single integer operation. Preserve
/// HandRank's category order above the two 13-bit strength fields.
#[inline]
pub(super) fn strength(cards: u64) -> u32 {
    match rank_seven(cards) {
        HandRank::HighCard(v) => v,
        HandRank::OnePair(v) => (1 << 26) | v,
        HandRank::TwoPair(v) => (2 << 26) | v,
        HandRank::ThreeOfAKind(v) => (3 << 26) | v,
        HandRank::Straight(v) => (4 << 26) | v,
        HandRank::Flush(v) => (5 << 26) | v,
        HandRank::FullHouse(v) => (6 << 26) | v,
        HandRank::FourOfAKind(v) => (7 << 26) | v,
        HandRank::StraightFlush(v) => (8 << 26) | v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{parse_card, Card, Rank, Suit};
    use crate::eval::rank_hand;
    use crate::solver::equity::{deck_minus, draw_prefix, EquityRng};

    fn compare([x, y, a, b, c, d, e]: [Card; 7]) -> HandRank {
        let board = BoardCards {
            flop: Some([a, b, c]),
            turn: Some(d),
            river: Some(e),
        };
        let hole = HoleCards::new(x, y);
        let actual = Board::from_board(&board).rank(&hole);
        assert_eq!(actual, rank_hand(&hole, &board), "{hole:?} {board:?}");
        actual
    }

    #[test]
    fn categories_kickers_and_split_pots_match_canonical_rank() {
        let check = |s: &str| {
            let mut cards = s.split_ascii_whitespace();
            compare(std::array::from_fn(|_| {
                parse_card(cards.next().unwrap()).unwrap()
            }))
        };
        assert_eq!(check("As Ks 2s 3s 4s 5s 6h"), HandRank::StraightFlush(0));
        assert_eq!(check("As Kh 2s 3s 4s 5d 6h"), HandRank::Straight(1));
        assert_eq!(check("As Kh 2s 3s 4s 5d 7h"), HandRank::Straight(0));
        assert_eq!(check("2d 3d As Ks Qs Js Ts"), HandRank::StraightFlush(9));
        assert_eq!(check("Ah Ad As Kh Ks Kc 2h"), check("Ac Ad As Kh Ks 2c 3h"));
        assert!(check("Ah Ad As Kh Ks Kc 2h") > check("Kh Kd Ks Ah As 2d 4c"));
        assert!(check("Kh Kd Ks Kc Ah 3d 4d") > check("Kh Kd Ks Kc Qh 3d 4d"));
        assert!(check("As Ks Qs Js 8s 7s 6s") > check("As Ks Qs Js 7s 6s 5s"));
        assert!(check("Ah Ad Ks Kd Qc Qs 2d") > check("Ah Ad Ks Kd Jc Js 2d"));
        assert!(check("As Kd Qs Jc 9h 6s 4s") > check("As Kd Qs Jc 8h 6s 4s"));
        assert!(check("Ah Ad Kc Qd Jh 6d 4c") > check("Ah Ad Kc Qd Th 6d 4c"));
        assert!(check("Ah Ad Ac Kd Jh 6d 4c") > check("Ah Ad Ac Kd Th 6d 4c"));
    }

    #[test]
    fn every_non_flush_rank_multiset_matches_canonical_rank() {
        // Sorted ranks allow cycling the suits without duplicates or flushes.
        fn visit(cards: &mut [Card; 7], i: usize, min: usize) -> usize {
            if i == cards.len() {
                compare(*cards);
                return 1;
            }
            let mut count = 0;
            for (index, rank) in Rank::ALL.into_iter().enumerate().skip(min) {
                if i >= 4 && cards[i - 4].rank == rank {
                    continue;
                }
                cards[i] = Card::new(rank, Suit::ALL[i % 4]);
                count += visit(cards, i + 1, index);
            }
            count
        }
        let mut cards = [Card::new(Rank::Two, Suit::Spades); 7];
        assert_eq!(visit(&mut cards, 0, 0), 49_205);
    }

    #[test]
    fn every_flush_rank_mask_matches_canonical_rank() {
        let mut count = 0;
        for mask in 0..=RANK_MASK {
            if !(5..=7).contains(&mask.count_ones()) {
                continue;
            }
            let mut cards = Rank::ALL
                .into_iter()
                .filter(|rank| mask & (1 << (*rank as u32)) != 0)
                .map(|rank| Card::new(rank, Suit::Clubs))
                .chain([
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Spades),
                ]);
            compare(std::array::from_fn(|_| cards.next().unwrap()));
            count += 1;
        }
        assert_eq!(count, 4_719);
    }

    #[test]
    fn seeded_seven_card_draws_match_canonical_rank() {
        let mut deck = deck_minus(&[]);
        for seed in [0, 1, 0x7312_efc5, u64::MAX] {
            let mut rng = EquityRng::new(seed);
            for _ in 0..25_000 {
                draw_prefix(&mut deck, 7, &mut rng);
                compare(deck[..7].try_into().unwrap());
            }
        }
    }
}
