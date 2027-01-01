//! Claw eligibility, catch and payout, shared by production and the verifier.
use crate::proof::Entropy;
use serde::{Deserialize, Serialize};

/// The price of a grab before players chose their own; receipts of that time
/// carry no `bet`.
pub const COST: i64 = 1;
/// The most one grab may stake.
pub const MAX_BET: i64 = crate::MAX_ALL_IN_BEANS;
/// A catch pays this many times the grab's price.
pub const PRIZE: i64 = 2;
/// The 0.01% jackpot catch pays 5 × the normal prize.
const JACKPOT_PRIZE: i64 = 5 * PRIZE;

pub fn valid_bet(bet: i64) -> bool {
    (1..=MAX_BET).contains(&bet)
}
/// 梭哈 from `balance`: everything up to [`MAX_BET`].
pub fn all_in(balance: i64) -> i64 {
    balance.clamp(0, MAX_BET)
}
pub const RADIUS: f64 = 0.28;
// One server-owned chance for every toy and every eligible aim.
pub const CATCH_PERCENT: u32 = 30;
pub const POSITIONS: [(f64, f64); 6] = [
    (-1.7, -1.1),
    (0.0, -1.1),
    (1.7, -1.1),
    (-0.65, 0.4),
    (0.6, 0.4),
    (1.85, 0.4),
];

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Aim {
    pub x: f64,
    pub z: f64,
}

impl Aim {
    pub fn valid(self) -> bool {
        self.x.is_finite() && self.z.is_finite() && self.x.abs() <= 2.1 && self.z.abs() <= 1.65
    }
}

#[derive(Serialize)]
pub struct Catch {
    pub aim: Aim,
    /// The grab's price; absent on a one-bean grab of the fixed-price cabinet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bet: Option<i64>,
    pub caught: Option<usize>,
    pub jackpot: bool,
    pub payout: i64,
}

/// `bet`: the grab's price, or `None` for a fixed-price grab of [`COST`].
pub fn settle(aim: Aim, bet: Option<i64>, entropy: &mut Entropy) -> Result<Catch, String> {
    if !aim.valid() {
        return Err("Invalid aim".into());
    }
    let price = bet.unwrap_or(COST);
    if !valid_bet(price) {
        return Err("Invalid grab price".into());
    }
    // The coordinate range fixes all operands to small finite numbers.
    let caught = POSITIONS
        .iter()
        .position(|(x, z)| {
            let dx = aim.x - x;
            let dz = aim.z - z;
            dx * dx + dz * dz <= RADIUS * RADIUS
        })
        .filter(|_| entropy.below(100) < u64::from(CATCH_PERCENT));
    let jackpot = caught.is_some() && entropy.below(10_000) == 0;
    let payout = match (caught, jackpot) {
        (None, _) => 0,
        (Some(_), true) => JACKPOT_PRIZE * price,
        (Some(_), false) => PRIZE * price,
    };
    Ok(Catch {
        aim,
        bet,
        caught,
        jackpot,
        payout,
    })
}
