//! Five-reel cascading slots draw and payout, shared by production and the verifier.
//!
//! One stake buys one paid spin and every free spin it leads to; the whole
//! round is drawn from the same entropy stream in the order written here.
//!
//! * The window is 5 reels × 3 rows. Cell `reel * 3 + row`, row 0 on top.
//!   Each cell is an independent weighted draw (`WEIGHTS`), reels left to
//!   right and rows top to bottom.
//! * A symbol pays when it (or a wild) stands on three or more adjacent reels
//!   starting from the first. Ways = the product of matching cells per reel.
//!   Win = stake / 10 × `PAYS` × ways × the cascade multiplier.
//! * Winning cells are removed, the rest sink, and the gaps are redrawn reel
//!   by reel from the top row down. This repeats until nothing pays.
//! * Paid spin multipliers per cascade: ×1, ×2, ×3, then ×5. Free spins share
//!   one multiplier that starts at ×2 and rises by one after each paying
//!   cascade until the round ends.
//! * Three or more scatters in the settled window award free spins (6 / 10 /
//!   15 on the paid spin, +3 during free spins, at most 50 per round).
//! * A round pays at most 250 × stake and ends when that is reached.
use crate::proof::Entropy;
use serde_json::{json, Value};

/// Ruleset of this file. The browser saves it with the stake before the draw
/// and the result repeats it, so a round cannot be settled under other rules.
pub const RULES: i64 = 2;
/// Pays are tenths of the stake, so a stake is a multiple of this step.
pub const BET_STEP: i64 = 10;
/// The most one spin may stake.
pub const MAX_STAKE: i64 = crate::MAX_ALL_IN_BEANS;

pub fn valid_stake(bet: i64) -> bool {
    (BET_STEP..=MAX_STAKE).contains(&bet) && bet % BET_STEP == 0
}
/// 梭哈 from `balance`: the largest stake it covers (0: not even the minimum).
pub fn all_in(balance: i64) -> i64 {
    balance.clamp(0, MAX_STAKE) / BET_STEP * BET_STEP
}
pub const REELS: usize = 5;
pub const ROWS: usize = 3;
pub const WILD: u8 = 6;
pub const SCATTER: u8 = 7;
/// Draw weights per symbol: cherry, lemon, grape, bell, diamond, seven, wild,
/// scatter. Wilds land on the three middle reels only.
pub const WEIGHTS: [[u64; 8]; 2] = [
    [17, 17, 17, 16, 15, 12, 0, 3],
    [17, 17, 17, 16, 15, 12, 2, 3],
];
/// Tenths of the stake per way for 3, 4 and 5 reels.
pub const PAYS: [[i64; 3]; 6] = [
    [1, 1, 3],
    [1, 2, 3],
    [1, 2, 4],
    [1, 2, 6],
    [2, 5, 12],
    [3, 10, 40],
];
pub const CASCADE_MULTIPLIERS: [i64; 4] = [1, 2, 3, 5];
pub const FREE_START_MULTIPLIER: i64 = 2;
pub const FREE_SPINS: [usize; 3] = [6, 10, 15];
pub const RETRIGGER: usize = 3;
pub const MAX_FREE_SPINS: usize = 50;
pub const MAX_WIN: i64 = 250;

type Grid = [u8; REELS * ROWS];

fn symbol(reel: usize, entropy: &mut Entropy) -> u8 {
    let weights = &WEIGHTS[usize::from(reel != 0 && reel != REELS - 1)];
    let mut at = entropy.below(weights.iter().sum());
    for (symbol, weight) in weights.iter().enumerate() {
        if at < *weight {
            return symbol as u8;
        }
        at -= weight;
    }
    unreachable!("weighted draw is below the total weight")
}

fn digits(symbols: &[u8]) -> String {
    symbols.iter().map(|s| char::from(b'0' + s)).collect()
}

/// One spin with its cascades. Returns the wire record, the beans won and the
/// scatters left in the settled window.
fn spin(unit: i64, free: Option<&mut i64>, entropy: &mut Entropy) -> (Value, i64, usize) {
    let mut free = free;
    let mut grid: Grid = [0; REELS * ROWS];
    for (cell, slot) in grid.iter_mut().enumerate() {
        *slot = symbol(cell / ROWS, entropy);
    }
    let opened = digits(&grid);
    let (mut steps, mut total) = (Vec::new(), 0);
    loop {
        let mut hit = [false; REELS * ROWS];
        let (mut wins, mut units) = (Vec::new(), 0);
        for pays in 0..PAYS.len() as u8 {
            let (mut ways, mut reels) = (1, 0);
            for reel in 0..REELS {
                let count = grid[reel * ROWS..(reel + 1) * ROWS]
                    .iter()
                    .filter(|s| **s == pays || **s == WILD)
                    .count() as i64;
                if count == 0 {
                    break;
                }
                ways *= count;
                reels += 1;
            }
            if reels < 3 {
                continue;
            }
            for cell in 0..reels * ROWS {
                hit[cell] |= grid[cell] == pays || grid[cell] == WILD;
            }
            let line = PAYS[usize::from(pays)][reels - 3] * ways;
            units += line;
            wins.push((pays, reels, ways, line));
        }
        if wins.is_empty() {
            break;
        }
        let multiplier = match free.as_deref() {
            Some(shared) => *shared,
            None => CASCADE_MULTIPLIERS[steps.len().min(CASCADE_MULTIPLIERS.len() - 1)],
        };
        if let Some(shared) = free.as_deref_mut() {
            *shared += 1;
        }
        let mut fill = Vec::new();
        for reel in 0..REELS {
            let column = reel * ROWS..(reel + 1) * ROWS;
            let kept: Vec<u8> = column
                .clone()
                .filter(|c| !hit[*c])
                .map(|c| grid[c])
                .collect();
            let gaps = ROWS - kept.len();
            for row in 0..gaps {
                grid[reel * ROWS + row] = symbol(reel, entropy);
                fill.push(grid[reel * ROWS + row]);
            }
            grid[reel * ROWS + gaps..(reel + 1) * ROWS].copy_from_slice(&kept);
        }
        let win = unit * units * multiplier;
        total += win;
        steps.push(json!({
            "hit": (0..REELS * ROWS).filter(|c| hit[*c]).collect::<Vec<_>>(),
            "wins": wins.iter().map(|(symbol, reels, ways, line)| {
                json!([symbol, reels, ways, unit * line * multiplier])
            }).collect::<Vec<_>>(),
            "mult": multiplier,
            "win": win,
            "fill": digits(&fill),
        }));
    }
    let scatters = grid.iter().filter(|s| **s == SCATTER).count();
    (json!({"grid": opened, "steps": steps}), total, scatters)
}

pub fn settle(bet: i64, entropy: &mut Entropy) -> Result<Value, String> {
    if !valid_stake(bet) {
        return Err("Invalid slots stake".into());
    }
    let (unit, cap) = (bet / 10, bet * MAX_WIN);
    let (mut record, mut total, scatters) = spin(unit, None, entropy);
    let mut left = match scatters {
        0..=2 => 0,
        more => FREE_SPINS[more.min(5) - 3],
    };
    record["free"] = json!(left);
    let mut spins = vec![record];
    let mut multiplier = FREE_START_MULTIPLIER;
    while left > 0 && spins.len() <= MAX_FREE_SPINS && total < cap {
        left -= 1;
        let (mut record, win, scatters) = spin(unit, Some(&mut multiplier), entropy);
        let more = if scatters >= 3 { RETRIGGER } else { 0 };
        left += more;
        total += win;
        record["free"] = json!(more);
        spins.push(record);
    }
    Ok(json!({"rules": RULES, "bet": bet, "payout": total.min(cap), "spins": spins}))
}

/// The three-reel rules of receipts issued before the cascading game; kept so
/// those draws stay verifiable.
pub fn settle_classic(bet: i64, entropy: &mut Entropy) -> Result<Value, String> {
    const MULTIPLIERS: [i64; 6] = [3, 5, 8, 14, 25, 45];
    if ![1, 10, 100, 1000].contains(&bet) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(seed: u64) -> Entropy {
        let mut bytes = [0; 32];
        bytes[..8].copy_from_slice(&seed.to_be_bytes());
        Entropy::new(bytes)
    }

    #[test]
    fn rounds_are_consistent_and_bounded() {
        let (mut paid, mut features) = (0, 0);
        const ROUNDS: i64 = 40_000;
        for seed in 0..ROUNDS as u64 {
            let round = settle(10, &mut stream(seed)).unwrap();
            let spins = round["spins"].as_array().unwrap();
            let mut won = 0;
            let mut left = 0;
            for (index, spin) in spins.iter().enumerate() {
                let mut grid: Vec<u8> = spin["grid"]
                    .as_str()
                    .unwrap()
                    .bytes()
                    .map(|b| b - b'0')
                    .collect();
                assert_eq!(grid.len(), REELS * ROWS);
                let mut expected = FREE_START_MULTIPLIER;
                for (step, cascade) in spin["steps"].as_array().unwrap().iter().enumerate() {
                    let lines: i64 = cascade["wins"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|w| w[3].as_i64().unwrap())
                        .sum();
                    assert_eq!(lines, cascade["win"].as_i64().unwrap());
                    assert!(lines > 0);
                    if index == 0 {
                        assert_eq!(cascade["mult"], CASCADE_MULTIPLIERS[step.min(3)]);
                    } else {
                        assert!(cascade["mult"].as_i64().unwrap() >= expected);
                        expected = cascade["mult"].as_i64().unwrap();
                    }
                    won += lines;
                    // Replay the cascade the way a client animates it.
                    let hit: Vec<usize> = cascade["hit"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| c.as_u64().unwrap() as usize)
                        .collect();
                    let mut fill = cascade["fill"].as_str().unwrap().bytes().map(|b| b - b'0');
                    for reel in 0..REELS {
                        let kept: Vec<u8> = (reel * ROWS..(reel + 1) * ROWS)
                            .filter(|c| !hit.contains(c))
                            .map(|c| grid[c])
                            .collect();
                        let gaps = ROWS - kept.len();
                        for row in 0..gaps {
                            grid[reel * ROWS + row] = fill.next().unwrap();
                        }
                        grid[reel * ROWS + gaps..(reel + 1) * ROWS].copy_from_slice(&kept);
                    }
                    assert!(fill.next().is_none());
                    assert!(grid[..ROWS]
                        .iter()
                        .chain(&grid[(REELS - 1) * ROWS..])
                        .all(|s| *s != WILD));
                }
                let scatters = grid.iter().filter(|s| **s == SCATTER).count();
                let free = spin["free"].as_u64().unwrap() as usize;
                assert_eq!(free > 0, scatters >= 3);
                if index > 0 {
                    left -= 1;
                }
                left += free;
            }
            assert!(spins.len() <= MAX_FREE_SPINS + 1);
            let payout = round["payout"].as_i64().unwrap();
            assert_eq!(payout, won.min(10 * MAX_WIN));
            assert!(left == 0 || payout == 10 * MAX_WIN || spins.len() == MAX_FREE_SPINS + 1);
            paid += payout;
            features += i64::from(spins.len() > 1);
        }
        // Long-run return is about 96%; this sample bounds gross mistakes.
        let returned = paid as f64 / (ROUNDS * 10) as f64;
        assert!((0.86..1.06).contains(&returned), "return {returned}");
        assert!(
            (ROUNDS / 90..ROUNDS / 40).contains(&features),
            "features {features}"
        );
    }

    #[test]
    fn stakes_scale_the_same_round() {
        let small = settle(10, &mut stream(7)).unwrap();
        let large = settle(1000, &mut stream(7)).unwrap();
        assert_eq!(
            small["payout"].as_i64().unwrap() * 100,
            large["payout"].as_i64().unwrap()
        );
        assert!(settle(1, &mut stream(7)).is_err());
    }

    #[test]
    fn any_step_of_ten_up_to_the_cap_is_a_stake() {
        for bet in [10, 30, 770, 123_450, MAX_STAKE] {
            assert!(valid_stake(bet), "{bet}");
            let round = settle(bet, &mut stream(7)).unwrap();
            let small = settle(10, &mut stream(7)).unwrap();
            assert_eq!(
                round["payout"].as_i64().unwrap(),
                small["payout"].as_i64().unwrap() * (bet / 10)
            );
        }
        for bet in [-10, 0, 5, 15, 1_001, MAX_STAKE + 10] {
            assert!(!valid_stake(bet), "{bet}");
            assert!(settle(bet, &mut stream(7)).is_err());
        }
    }

    #[test]
    fn all_in_stakes_what_the_balance_covers() {
        for (balance, stake) in [
            (-5, 0),
            (9, 0),
            (10, 10),
            (1_239, 1_230),
            (MAX_STAKE * 9, MAX_STAKE),
        ] {
            assert_eq!(all_in(balance), stake);
        }
    }
}
