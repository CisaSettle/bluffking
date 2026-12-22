//! Five random opponents in the coach's Monte Carlo estimate. Shuffle the
//! original deck in its original order, encoding each card once as a bit.
//! Keep all tables local to this one estimate.

use super::{
    card_index, draw_prefix, mc_rank::strength, simulate, Card, EquityInput, EquityResult,
    EquityRng,
};

pub(super) fn estimate(
    input: &EquityInput,
    remaining: &[Card],
    trials: u32,
    missing: usize,
) -> EquityResult {
    // Each street fixes both the deck length and the Fisher–Yates prefix.
    // The caller leaves unusual partial boards on the general path.
    match missing {
        0 => simulate(trials, input.early_stop, showdowns::<0>(input, remaining)),
        1 => simulate(trials, input.early_stop, showdowns::<1>(input, remaining)),
        2 => simulate(trials, input.early_stop, showdowns::<2>(input, remaining)),
        _ => simulate(trials, input.early_stop, showdowns::<5>(input, remaining)),
    }
}

fn bit(card: Card) -> u64 {
    1 << card_index(card)
}

#[inline]
fn pair(a: u64, b: u64) -> usize {
    (a.trailing_zeros() * 52 + b.trailing_zeros()) as usize
}

pub(super) fn showdowns<const MISSING: usize>(
    input: &EquityInput,
    remaining: &[Card],
) -> impl FnMut() -> Option<u32> {
    // Two hero cards and 5 - MISSING community cards are excluded.
    let n = 45 + MISSING;
    debug_assert_eq!(remaining.len(), n);
    let mut deck = [0u64; 50];
    for (slot, card) in deck.iter_mut().zip(remaining) {
        *slot = bit(*card);
    }
    let board = input.board.iter().fold(0, |mask, c| mask | bit(c));
    let hero = bit(input.hero.card1) | bit(input.hero.card2);
    let river_hero = if MISSING == 0 {
        strength(board | hero)
    } else {
        0
    };

    // River: 990 possible opponent holdings against a fixed hero.
    // Flop: 1,081 possible unordered runouts for the hero.
    // Store both orders so no sorting or cache-miss branch is needed.
    let ranks = match MISSING {
        0 | 2 => {
            let mut ranks = vec![0; 52 * 52];
            let base = if MISSING == 0 { board } else { board | hero };
            for (i, &a) in deck[..n].iter().enumerate() {
                for &b in &deck[..i] {
                    let rank = strength(base | a | b);
                    ranks[pair(a, b)] = rank;
                    ranks[pair(b, a)] = rank;
                }
            }
            ranks
        }
        1 => {
            let mut ranks = vec![0; 52];
            for &card in &deck[..n] {
                ranks[card.trailing_zeros() as usize] = strength(board | hero | card);
            }
            ranks
        }
        _ => Vec::new(),
    };

    let mut rng = EquityRng::new(input.seed);
    move || {
        // Consume the whole draw before comparing hands, even if the first
        // opponent wins. Retain this exact permutation for the next trial.
        draw_prefix(&mut deck[..n], MISSING + 10, &mut rng);
        let complete = deck[..MISSING].iter().fold(board, |mask, &c| mask | c);
        let hero_rank = match MISSING {
            0 => river_hero,
            1 => ranks[deck[0].trailing_zeros() as usize],
            2 => ranks[pair(deck[0], deck[1])],
            _ => strength(complete | hero),
        };
        let mut tied = 0;
        for hand in deck[MISSING..MISSING + 10].as_chunks::<2>().0 {
            let rank = if MISSING == 0 {
                ranks[pair(hand[0], hand[1])]
            } else {
                strength(complete | hand[0] | hand[1])
            };
            if rank > hero_rank {
                return None;
            }
            tied += u32::from(rank == hero_rank);
        }
        Some(tied)
    }
}
