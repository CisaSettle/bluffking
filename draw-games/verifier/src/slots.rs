//! Three-reel slots draw and payout, shared by production and the verifier.
use crate::proof::Entropy;
use serde_json::{json, Value};

pub const BETS: [i64; 4] = [1, 10, 100, 1000];
const MULTIPLIERS: [i64; 6] = [3, 5, 8, 14, 25, 45];

pub fn settle(bet: i64, entropy: &mut Entropy) -> Result<Value, String> {
    if !BETS.contains(&bet) {
        return Err("Invalid slots stake".into());
    }
    let reels: [usize; 3] = std::array::from_fn(|_| entropy.below(6) as usize);
    let [a, b, c] = reels;
    let multiplier = if a == b && b == c {
        MULTIPLIERS[a]
    } else if a == b || b == c || a == c {
        1
    } else {
        0
    };
    let payout = bet * multiplier;
    let jackpot_bonus = if payout > 0 && entropy.below(10_000) == 0 {
        bet * 5 * MULTIPLIERS[5]
    } else {
        0
    };
    Ok(json!({"bet": bet, "payout": payout, "reels": reels, "jackpot_bonus": jackpot_bonus}))
}
