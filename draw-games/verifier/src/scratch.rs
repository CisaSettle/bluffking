//! Reproducible scratch cards and their prize calculation.
//!
//! A purchase consumes one verified entropy stream. Cards are generated in
//! index order; each consumes six numbers and then its lucky number. A card's
//! seed is disclosed only after all its spots are revealed (batches reveal
//! every card immediately).

use crate::proof::{Entropy, Reveal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_BATCH_CARDS: usize = 1_000;
/// Default face value for the lottery catalog.
pub const COST: i64 = 1;
/// The most one card may cost. Prizes are multiples of the face value.
pub const MAX_FACE_VALUE: i64 = crate::MAX_ALL_IN_BEANS;

/// A card's face value is any whole number of beans up to [`MAX_FACE_VALUE`].
pub fn valid_face(cost: i64) -> bool {
    (COST..=MAX_FACE_VALUE).contains(&cost)
}

/// Number-match prize per spot showing the lucky number, in multiples of the face value. Each spot matches with probability 1/30: return 21/30 = 70%.
pub const PRIZES: [i64; 6] = [1, 1, 2, 2, 5, 10];

/// Cards an ALL-IN of `balance` beans buys (capped at [`MAX_BATCH_CARDS`]).
pub fn all_in_count(balance: i64, cost: i64) -> usize {
    usize::try_from(balance.max(0) / cost)
        .unwrap_or(MAX_BATCH_CARDS)
        .min(MAX_BATCH_CARDS)
}

/// Service prize drawn per card, additive to the number-match payout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reward {
    Beans { amount: i64 },
}

/// The one reward table: saved in pre-purchase receipts and sent with purchases.
pub const REWARD_VERSION: u8 = 3;
/// Service reward buckets out of 10,000 draws per card: (draws, face-value multiplier).
/// Expected value 0.15 beans per 1-bean card, so a card returns 85% in all.
pub const REWARD_TABLE: [(u64, i64); 3] = [(10, 10), (4, 100), (1, 1_000)];

impl Reward {
    /// Beans credited when a card holding this stored reward settles.
    pub fn settled_beans(&self) -> Result<i64, String> {
        match self {
            Reward::Beans { amount } if *amount > 0 => Ok(*amount),
            _ => Err("invalid scratch service reward".into()),
        }
    }
}

/// Reproducible reward suffix after the current purchase's number draws.
pub fn rewards(
    reveal: &Reveal,
    cost: i64,
    count: usize,
    version: u8,
) -> Result<Vec<Option<Reward>>, String> {
    if reveal.commitment.game != "scratch"
        || !valid_face(cost)
        || !(1..=MAX_BATCH_CARDS).contains(&count)
        || version != REWARD_VERSION
    {
        return Err("invalid service reward purchase".into());
    }
    let mut entropy = reveal.entropy()?;
    for _ in 0..count * 7 {
        entropy.below(30);
    }
    Ok(draw_rewards(&mut entropy, cost, count))
}

fn draw_rewards(entropy: &mut Entropy, cost: i64, count: usize) -> Vec<Option<Reward>> {
    (0..count)
        .map(|_| {
            let mut draw = entropy.below(10_000);
            for (draws, amount) in REWARD_TABLE {
                if draw < draws {
                    return Some(Reward::Beans {
                        amount: cost * amount,
                    });
                }
                draw -= draws;
            }
            None
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub numbers: [i16; 6],
    pub lucky: i16,
    pub prize: i64,
    pub hits: i16,
}

/// The same award calculation is used by the server and independent verifier.
pub fn payout(cost: i64, lucky: i16, numbers: &[i16; 6]) -> Result<(i64, i16), String> {
    if !valid_face(cost)
        || !(1..=30).contains(&lucky)
        || numbers.iter().any(|number| !(1..=30).contains(number))
    {
        return Err("invalid scratch card".into());
    }
    let mut prize = 0;
    let mut hits = 0;
    for (number, multiplier) in numbers.iter().zip(PRIZES) {
        if *number == lucky {
            prize += cost * multiplier;
            hits += 1;
        }
    }
    Ok((prize, hits))
}

/// Replay every card in a purchase, without an operating-system RNG.
pub fn generate(reveal: &Reveal, cost: i64, count: usize) -> Result<Vec<Card>, String> {
    generate_cards(reveal, cost, count).map(|(cards, _)| cards)
}

/// Continue from the number draws to the reward suffix using the same verified stream.
pub fn generate_with_rewards(
    reveal: &Reveal,
    cost: i64,
    count: usize,
    version: u8,
) -> Result<(Vec<Card>, Vec<Option<Reward>>), String> {
    if version != REWARD_VERSION {
        return Err("invalid service reward purchase".into());
    }
    let (cards, mut entropy) = generate_cards(reveal, cost, count)?;
    Ok((cards, draw_rewards(&mut entropy, cost, count)))
}

fn generate_cards(
    reveal: &Reveal,
    cost: i64,
    count: usize,
) -> Result<(Vec<Card>, Entropy), String> {
    if reveal.commitment.game != "scratch" {
        return Err("scratch proof has a different game".into());
    }
    if !valid_face(cost) || !(1..=MAX_BATCH_CARDS).contains(&count) {
        return Err("invalid scratch purchase".into());
    }
    let mut entropy = reveal.entropy()?;
    let mut cards = Vec::with_capacity(count);
    for _ in 0..count {
        let numbers = std::array::from_fn(|_| entropy.below(30) as i16 + 1);
        let lucky = entropy.below(30) as i16 + 1;
        let (prize, hits) = payout(cost, lucky, &numbers)?;
        cards.push(Card {
            numbers,
            lucky,
            prize,
            hits,
        });
    }
    Ok((cards, entropy))
}

pub fn replay(reveal: &Reveal, cost: i64, count: usize, index: usize) -> Result<Card, String> {
    if index >= count {
        return Err("scratch card index is outside the purchase".into());
    }
    generate(reveal, cost, count)?
        .into_iter()
        .nth(index)
        .ok_or_else(|| "scratch card index is outside the purchase".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    kind: String,
    reveal: Reveal,
    cost: i64,
    count: usize,
    index: usize,
    numbers: [i16; 6],
    lucky: i16,
    prize: i64,
    hits: i16,
    reward_version: u8,
    #[serde(default)]
    reward: Option<Reward>,
}

/// Verify the commitment, reproduce the card and check the reported award.
/// This verifies the supplied receipt; comparing its commitment with the one
/// retained before purchase is necessary to establish the pre-purchase promise.
pub fn verify(value: &Value) -> Result<Value, String> {
    let receipt: Receipt = serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid scratch receipt: {error}"))?;
    if receipt.kind != "scratch" {
        return Err("receipt is not a scratch card".into());
    }
    let card = replay(&receipt.reveal, receipt.cost, receipt.count, receipt.index)?;
    if receipt.numbers != card.numbers
        || receipt.lucky != card.lucky
        || receipt.prize != card.prize
        || receipt.hits != card.hits
    {
        return Err("scratch card or prize differs from the committed draw".into());
    }
    if receipt.reward_version != REWARD_VERSION {
        return Err("unsupported scratch reward version".into());
    }
    let expected = rewards(
        &receipt.reveal,
        receipt.cost,
        receipt.count,
        receipt.reward_version,
    )?;
    if expected[receipt.index] != receipt.reward {
        return Err("service reward differs from the committed draw".into());
    }
    Ok(json!({
        "reward_version": receipt.reward_version,
        "reward": receipt.reward,
        "reward_beans": receipt.reward.as_ref().map(Reward::settled_beans).transpose()?,
        "verified": true,
        "kind": "scratch",
        "draw_id": receipt.reveal.commitment.draw_id,
        "cost": receipt.cost,
        "count": receipt.count,
        "index": receipt.index,
        "numbers": card.numbers,
        "lucky": card.lucky,
        "prize": card.prize,
        "hits": card.hits,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_face_values_preserve_bonus_draws_and_scale_payouts() {
        let seed = "00".repeat(32);
        for (id, multiplier) in [("34", 10), ("3526", 100), ("2773", 1000)] {
            let reveal = Reveal {
                commitment: crate::proof::commit("scratch", id, &seed).unwrap(),
                server_seed: seed.clone(),
                client_seed: seed.clone(),
            };
            for cost in [COST, 10, 37, 100, 1_000, MAX_FACE_VALUE] {
                assert_eq!(payout(cost, 4, &[4; 6]).unwrap(), (21 * cost, 6));
                assert_eq!(
                    rewards(&reveal, cost, 1, REWARD_VERSION).unwrap(),
                    vec![Some(Reward::Beans {
                        amount: cost * multiplier
                    })]
                );
            }
            for count in [1, 10, MAX_BATCH_CARDS] {
                let combined = generate_with_rewards(&reveal, COST, count, REWARD_VERSION).unwrap();
                assert_eq!(combined.0, generate(&reveal, COST, count).unwrap());
                assert_eq!(
                    combined.1,
                    rewards(&reveal, COST, count, REWARD_VERSION).unwrap()
                );
            }
            assert!(generate(&reveal, 0, 1).is_err());
            assert!(generate(&reveal, MAX_FACE_VALUE + 1, 1).is_err());
        }
    }
}
