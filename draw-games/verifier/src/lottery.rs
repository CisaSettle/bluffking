//! Tickets a station sells and what they win: entry normalisation, 注数 and
//! the closed-form prize of a 复式 ticket. Unit prices and payout tables are
//! the client's current constants (`client-game/src/views/games/*/`). These
//! are fixed practice gold-bean prizes, not real-money lottery pool prizes.
use crate::proof::{seed_bytes, sha256_fields, Entropy};
use chrono::{FixedOffset, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_STAKES: i64 = 100;
/// One manual 秒秒彩 selection can use the full bean cap.
pub const MAX_MULTIPLIER: i64 = crate::MAX_ALL_IN_BEANS / MIAOMIAO_UNIT;
pub const MAX_ALL_IN_GROUPS: usize = 10;
pub fn all_in_stakes(balance: i64, unit: i64) -> i64 {
    balance.min(crate::MAX_ALL_IN_BEANS) / unit
}

pub fn ticket_limit_for_unit(unit: i64) -> i64 {
    all_in_stakes(crate::MAX_ALL_IN_BEANS, unit) / MAX_ALL_IN_GROUPS as i64
}
pub const MAX_STAKES_PER_PERIOD: i64 = 1_000;

pub const SSQ_RED_MAX: u8 = 33;
pub const SSQ_BLUE_MAX: u8 = 16;
pub const DLT_FRONT_MAX: u8 = 35;
pub const DLT_BACK_MAX: u8 = 12;
pub const TOTO_MAX: u8 = 49;
pub const HAPPY8_MAX: u8 = 80;
pub const HAPPY8_DRAW: usize = 20;

/// Beans per winning 注 (stake included) by prize group, at [`Game::unit`]
/// beans per 注 (SSQ/DLT 2, TOTO 1).
pub const SSQ_PRIZE: [i64; 7] = [0, 2_000_000, 200_000, 3_000, 200, 10, 5];
/// Seven prize tiers under the 2026 DLT matching rules, in practice beans.
pub const DLT_PRIZE: [i64; 8] = [0, 2_000_000, 200_000, 5_000, 300, 150, 15, 5];
pub const TOTO_PRIZE: [i64; 8] = [0, 1_000_000, 100_000, 1_000, 300, 50, 25, 10];
/// 六合彩 特码: beans per winning 1-bean 注 (return 42/49, ~86%). Its 六码
/// entries pay [`TOTO_PRIZE`].
pub const MARKSIX_SPECIAL: i64 = 42;
/// Tier of a winning 特码 ticket, after the seven 六码 prize groups.
pub const MARKSIX_SPECIAL_TIER: i16 = 8;
/// 福彩3D at 2 beans per 注: 520×, 173× and 86.5× the stake (return ~52%).
pub const FC3D_STRAIGHT: i64 = 1_040;
pub const FC3D_GROUP3: i64 = 346;
pub const FC3D_GROUP6: i64 = 173;
/// 秒秒彩 per-注 price under the 28 rules; [`Bet`] prizes are whole beans at it.
pub const MIAOMIAO_UNIT: i64 = 20;
/// Price of a legacy [`Pick`] 注.
pub const LEGACY_UNIT: i64 = 2;
/// 数字 (exact sum) beans per winning 20-bean 注 by `min(sum, 27 - sum)`:
/// 488×, 128×, 88×, 58×, 48×, 38×, 28×, 18×, 15×, 15×, 14×, 13×, 12×, 11×.
pub const SUM_PRIZE: [i64; 14] = [
    9_760, 2_560, 1_760, 1_160, 960, 760, 560, 360, 300, 300, 280, 260, 240, 220,
];

/// 秒秒彩 (28 rules): one 注 about the sum (0–27) or pattern of the three
/// drawn digits. Declared in ticket order; [`Bet::Sum`] last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bet {
    /// Sum 14–27.
    Big,
    /// Sum 0–13.
    Small,
    Odd,
    Even,
    BigOdd,
    BigEven,
    SmallOdd,
    SmallEven,
    /// 极大: sum 22–27.
    Max,
    /// 极小: sum 0–5.
    Min,
    /// 龙: sum % 3 == 0.
    Dragon,
    /// 虎: sum % 3 == 1.
    Tiger,
    /// 豹: sum % 3 == 2.
    Leopard,
    Triple,
    /// Three neighbouring digits in any order; 9 and 0 are neighbours.
    Straight,
    /// Exactly two equal digits.
    Pair,
    /// 数字: this exact sum.
    Sum(u8),
}

/// What one 注 does at a draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Lose,
    /// 回本: the stake comes back.
    Refund,
    Win,
}

impl Bet {
    pub const NAMED: [Bet; 16] = [
        Bet::Big,
        Bet::Small,
        Bet::Odd,
        Bet::Even,
        Bet::BigOdd,
        Bet::BigEven,
        Bet::SmallOdd,
        Bet::SmallEven,
        Bet::Max,
        Bet::Min,
        Bet::Dragon,
        Bet::Tiger,
        Bet::Leopard,
        Bet::Triple,
        Bet::Straight,
        Bet::Pair,
    ];
    const COUNT: usize = Self::NAMED.len() + 28;

    fn name(self) -> String {
        match self {
            Bet::Big => "big".into(),
            Bet::Small => "small".into(),
            Bet::Odd => "odd".into(),
            Bet::Even => "even".into(),
            Bet::BigOdd => "big_odd".into(),
            Bet::BigEven => "big_even".into(),
            Bet::SmallOdd => "small_odd".into(),
            Bet::SmallEven => "small_even".into(),
            Bet::Max => "max".into(),
            Bet::Min => "min".into(),
            Bet::Dragon => "dragon".into(),
            Bet::Tiger => "tiger".into(),
            Bet::Leopard => "leopard".into(),
            Bet::Triple => "triple".into(),
            Bet::Straight => "straight".into(),
            Bet::Pair => "pair".into(),
            Bet::Sum(n) => format!("sum{n}"),
        }
    }

    fn parse(name: &str) -> Option<Bet> {
        if let Some(n) = name.strip_prefix("sum") {
            let n: u8 = n.parse().ok()?;
            return (n <= 27 && n.to_string() == name[3..]).then_some(Bet::Sum(n));
        }
        Bet::NAMED.into_iter().find(|bet| bet.name() == name)
    }

    /// The 28 rules: 13 refunds 小/单/小单, 14 refunds 大/双/大双, and a pair
    /// adding to 13 or 14 refunds 对子. A pair, straight or triple never
    /// voids 大小单双 or a combination: they pay as usual.
    pub fn outcome(self, digits: [i16; 3]) -> Outcome {
        let [a, b, c] = digits;
        let sum = a + b + c;
        let (big, odd) = (sum >= 14, sum % 2 == 1);
        let kinds = [a, b, c]
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let refund = match self {
            Bet::Small | Bet::Odd | Bet::SmallOdd => sum == 13,
            Bet::Big | Bet::Even | Bet::BigEven => sum == 14,
            Bet::Pair => kinds == 2 && (sum == 13 || sum == 14),
            _ => false,
        };
        if refund {
            return Outcome::Refund;
        }
        let won = match self {
            Bet::Big => big,
            Bet::Small => !big,
            Bet::Odd => odd,
            Bet::Even => !odd,
            Bet::BigOdd => big && odd,
            Bet::BigEven => big && !odd,
            Bet::SmallOdd => !big && odd,
            Bet::SmallEven => !big && !odd,
            Bet::Max => sum >= 22,
            Bet::Min => sum <= 5,
            Bet::Dragon => sum % 3 == 0,
            Bet::Tiger => sum % 3 == 1,
            Bet::Leopard => sum % 3 == 2,
            Bet::Triple => kinds == 1,
            Bet::Straight => {
                (0..10).any(|low| (0..3).all(|step| digits.contains(&((low + step) % 10))))
            }
            Bet::Pair => kinds == 2,
            Bet::Sum(n) => sum == i16::from(n),
        };
        if won {
            Outcome::Win
        } else {
            Outcome::Lose
        }
    }

    /// Beans per winning 20-bean 注 (stake included) and its tier (1 豹子,
    /// 2 顺子, 3 对子, 4 大小单双/龙虎豹, 5 数字, 6 极大极小, 7 组合; tiers 1–4
    /// keep their legacy [`Pick`] meaning). Returns at a fair draw: 大小单双
    /// 96.75%, 大单/小双 97%, 大双/小单 96.7%, 龙虎豹 ~95%, 顺子 90%,
    /// 极大极小 84%, 对子 75%, 豹子 66%, 数字 38–90%.
    pub fn prize(self) -> (i64, i16) {
        match self {
            Bet::Triple => (1_320, 1),
            Bet::Straight => (300, 2),
            Bet::Pair => (60, 3),
            Bet::Big | Bet::Small | Bet::Odd | Bet::Even => (42, 4),
            Bet::Dragon | Bet::Tiger | Bet::Leopard => (57, 4),
            Bet::Sum(n) => (SUM_PRIZE[usize::from(n.min(27 - n))], 5),
            Bet::Max | Bet::Min => (300, 6),
            Bet::BigOdd | Bet::SmallEven => (84, 7),
            Bet::BigEven | Bet::SmallOdd => (92, 7),
        }
    }
}

/// Tier of a 秒秒彩 ticket whose only returns are 回本 refunds.
pub const REFUND_TIER: i16 = 8;

impl Serialize for Bet {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.name())
    }
}

impl<'de> Deserialize<'de> for Bet {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Bet::parse(&name).ok_or_else(|| serde::de::Error::custom("unknown bet"))
    }
}

/// Legacy 秒秒彩 pick (entries `{"picks": [...]}`, 2 beans per 注, a triple
/// beats 大小单双). Only stored tickets bought before the 28 rules use it;
/// purchases are refused. Remove with [`LEGACY_UNIT`] once the 30-day ticket
/// retention has deleted every such ticket (after 2027-01-15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    /// Digit sum 14–27.
    Big,
    /// Digit sum 0–13.
    Small,
    Odd,
    Even,
    /// Exactly two equal digits.
    Pair,
    /// Three neighbouring digits in any order; 9 and 0 are neighbours.
    Straight,
    Triple,
}

impl Pick {
    const COUNT: usize = 7;

    fn wins(self, digits: [i16; 3]) -> bool {
        let [a, b, c] = digits;
        let sum = a + b + c;
        let triple = a == b && b == c;
        match self {
            Pick::Big => !triple && sum >= 14,
            Pick::Small => !triple && sum <= 13,
            Pick::Odd => !triple && sum % 2 == 1,
            Pick::Even => !triple && sum % 2 == 0,
            Pick::Pair => !triple && (a == b || b == c || a == c),
            Pick::Straight => {
                (0..10).any(|low| (0..3).all(|step| digits.contains(&((low + step) % 10))))
            }
            Pick::Triple => triple,
        }
    }
    /// Beans per winning 注 (stake included) and its tier. Returns: 大小单双
    /// 99%, 对子 94.5%, 顺子 and 豹子 96%.
    fn prize(self) -> (i64, i16) {
        match self {
            Pick::Triple => (192, 1),
            Pick::Straight => (32, 2),
            Pick::Pair => (7, 3),
            Pick::Big | Pick::Small | Pick::Odd | Pick::Even => (4, 4),
        }
    }
}

/// A jackpot ticket also earns this many times one top-tier stake prize.
pub const JACKPOT_BONUS_FACTOR: i64 = 5;

/// Happy8 beans per 2-bean 注 (stake included) by picks × hits.
pub fn happy8_prize(picks: usize, hits: usize) -> i64 {
    match (picks, hits) {
        (1, 1) => 5,
        (2, 2) => 19,
        (3, 2) => 3,
        (3, 3) => 52,
        (4, 2) => 3,
        (4, 3) => 5,
        (4, 4) => 93,
        (5, 3) => 3,
        (5, 4) => 20,
        (5, 5) => 1_000,
        (6, 3) => 3,
        (6, 4) => 10,
        (6, 5) => 30,
        (6, 6) => 2_880,
        (7, 0) => 2,
        (7, 4) => 4,
        (7, 5) => 30,
        (7, 6) => 300,
        (7, 7) => 8_500,
        (8, 0) => 2,
        (8, 4) => 3,
        (8, 5) => 10,
        (8, 6) => 80,
        (8, 7) => 800,
        (8, 8) => 50_000,
        (9, 0) => 2,
        (9, 4) => 3,
        (9, 5) => 5,
        (9, 6) => 22,
        (9, 7) => 225,
        (9, 8) => 2_000,
        (9, 9) => 250_000,
        (10, 0) => 2,
        (10, 5) => 3,
        (10, 6) => 5,
        (10, 7) => 80,
        (10, 8) => 720,
        (10, 9) => 8_000,
        (10, 10) => 5_000_000,
        _ => 0,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// 6–12 red of 1–33 × 1–16 blue of 1–16.
    Ssq { red: Vec<u8>, blue: Vec<u8> },
    /// 5–8 front of 1–35 × 2–12 back of 1–12, at most 100 single stakes.
    Dlt { front: Vec<u8>, back: Vec<u8> },
    /// 6–9 of 1–49 (system 7/8/9).
    Toto { numbers: Vec<u8> },
    /// 六合彩 特码: every number of 1–49 is one 注 on the additional ball.
    Special(Vec<u8>),
    /// 六合彩 六码: 6–9 of 1–49, priced like a TOTO entry.
    Six(Vec<u8>),
    /// 1–10 of 1–80.
    Happy8 { numbers: Vec<u8> },
    /// 直选: a digit set per position.
    Straight([Vec<u8>; 3]),
    /// 组三: every ordered pair (x, y) of the picks is one 注 x x y.
    Group3(Vec<u8>),
    /// 组六: every triple of the picks.
    Group6(Vec<u8>),
    /// 秒秒彩: every bet is one 注.
    Bets(Vec<Bet>),
    /// Legacy 秒秒彩 ticket: every pick is one 注 (stored tickets only).
    Picks(Vec<Pick>),
}

#[derive(Debug)]
pub struct Invalid;

fn numbers(
    value: &Value,
    min_len: usize,
    max_len: usize,
    lo: u8,
    hi: u8,
) -> Result<Vec<u8>, Invalid> {
    let items = value.as_array().ok_or(Invalid)?;
    if items.len() > 64 {
        return Err(Invalid);
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let n = item.as_u64().ok_or(Invalid)?;
        if n < u64::from(lo) || n > u64::from(hi) {
            return Err(Invalid);
        }
        out.push(n as u8);
    }
    out.sort_unstable();
    out.dedup();
    if out.len() < min_len || out.len() > max_len {
        return Err(Invalid);
    }
    Ok(out)
}

/// DLT selections must be distinct; other games deduplicate via `numbers`.
fn distinct_numbers(
    value: &Value,
    min_len: usize,
    max_len: usize,
    lo: u8,
    hi: u8,
) -> Result<Vec<u8>, Invalid> {
    let submitted_len = value.as_array().ok_or(Invalid)?.len();
    let out = numbers(value, min_len, max_len, lo, hi)?;
    if out.len() != submitted_len {
        return Err(Invalid);
    }
    Ok(out)
}

fn object_keys(value: &Value, allowed: &[&str]) -> Result<(), Invalid> {
    let object = value.as_object().ok_or(Invalid)?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Invalid);
    }
    Ok(())
}

impl Entry {
    /// Sorts one submitted entry; DLT rejects duplicates, other games deduplicate.
    pub fn parse(game: Game, value: &Value) -> Result<Entry, Invalid> {
        let entry = match game {
            Game::Ssq => {
                object_keys(value, &["red", "blue"])?;
                Entry::Ssq {
                    red: numbers(&value["red"], 6, 12, 1, SSQ_RED_MAX)?,
                    blue: numbers(&value["blue"], 1, 16, 1, SSQ_BLUE_MAX)?,
                }
            }
            Game::Dlt => {
                object_keys(value, &["front", "back"])?;
                Entry::Dlt {
                    front: distinct_numbers(&value["front"], 5, 8, 1, DLT_FRONT_MAX)?,
                    back: distinct_numbers(&value["back"], 2, 12, 1, DLT_BACK_MAX)?,
                }
            }
            Game::Toto => {
                object_keys(value, &["numbers"])?;
                Entry::Toto {
                    numbers: numbers(&value["numbers"], 6, 9, 1, TOTO_MAX)?,
                }
            }
            Game::Marksix => {
                object_keys(value, &["mode", "numbers"])?;
                match value["mode"].as_str().ok_or(Invalid)? {
                    "special" => Entry::Special(numbers(
                        &value["numbers"],
                        1,
                        usize::from(TOTO_MAX),
                        1,
                        TOTO_MAX,
                    )?),
                    "six" => Entry::Six(numbers(&value["numbers"], 6, 9, 1, TOTO_MAX)?),
                    _ => return Err(Invalid),
                }
            }
            Game::Happy8 => {
                object_keys(value, &["numbers"])?;
                Entry::Happy8 {
                    numbers: numbers(&value["numbers"], 1, 10, 1, HAPPY8_MAX)?,
                }
            }
            Game::Fucai3d => {
                object_keys(value, &["mode", "digits"])?;
                match value["mode"].as_str().ok_or(Invalid)? {
                    "straight" => {
                        let sets = value["digits"].as_array().ok_or(Invalid)?;
                        if sets.len() != 3 {
                            return Err(Invalid);
                        }
                        Entry::Straight([
                            numbers(&sets[0], 1, 10, 0, 9)?,
                            numbers(&sets[1], 1, 10, 0, 9)?,
                            numbers(&sets[2], 1, 10, 0, 9)?,
                        ])
                    }
                    "group3" => Entry::Group3(numbers(&value["digits"], 2, 10, 0, 9)?),
                    "group6" => Entry::Group6(numbers(&value["digits"], 3, 9, 0, 9)?),
                    _ => return Err(Invalid),
                }
            }
            Game::Miaomiao => {
                object_keys(value, &["bets"])?;
                let mut bets = Vec::<Bet>::deserialize(&value["bets"]).map_err(|_| Invalid)?;
                bets.sort_unstable();
                bets.dedup();
                if !(1..=Bet::COUNT).contains(&bets.len()) {
                    return Err(Invalid);
                }
                Entry::Bets(bets)
            }
            Game::Scratch => return Err(Invalid),
        };
        if entry.stakes() > MAX_STAKES {
            return Err(Invalid);
        }
        Ok(entry)
    }

    /// Re-reads a stored entry (written by [`Entry::to_value`]), including a
    /// legacy 秒秒彩 ticket that purchases no longer accept.
    pub fn from_stored(game: Game, value: &Value) -> Option<Entry> {
        if game == Game::Miaomiao && value.get("picks").is_some() {
            object_keys(value, &["picks"]).ok()?;
            let mut picks = Vec::<Pick>::deserialize(&value["picks"]).ok()?;
            picks.sort_unstable();
            picks.dedup();
            return (1..=Pick::COUNT)
                .contains(&picks.len())
                .then_some(Entry::Picks(picks));
        }
        Entry::parse(game, value).ok()
    }

    /// Beans per 注: the game's price, or a legacy ticket's.
    pub fn unit(&self, game: Game) -> i64 {
        match self {
            Entry::Picks(_) => LEGACY_UNIT,
            _ => game.unit(),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Entry::Ssq { red, blue } => json!({ "red": red, "blue": blue }),
            Entry::Dlt { front, back } => json!({ "front": front, "back": back }),
            Entry::Toto { numbers } | Entry::Happy8 { numbers } => json!({ "numbers": numbers }),
            Entry::Special(numbers) => json!({ "mode": "special", "numbers": numbers }),
            Entry::Six(numbers) => json!({ "mode": "six", "numbers": numbers }),
            Entry::Straight(sets) => json!({ "mode": "straight", "digits": sets }),
            Entry::Group3(digits) => json!({ "mode": "group3", "digits": digits }),
            Entry::Group6(digits) => json!({ "mode": "group6", "digits": digits }),
            Entry::Bets(bets) => json!({ "bets": bets }),
            Entry::Picks(picks) => json!({ "picks": picks }),
        }
    }

    /// 注数 of the ticket.
    pub fn stakes(&self) -> i64 {
        match self {
            Entry::Ssq { red, blue } => choose(red.len(), 6) * blue.len() as i64,
            Entry::Dlt { front, back } => choose(front.len(), 5) * choose(back.len(), 2),
            Entry::Toto { numbers } | Entry::Six(numbers) => choose(numbers.len(), 6),
            Entry::Special(numbers) => numbers.len() as i64,
            Entry::Happy8 { .. } => 1,
            Entry::Straight(sets) => sets.iter().map(|s| s.len() as i64).product(),
            Entry::Group3(digits) => {
                let n = digits.len() as i64;
                n * (n - 1)
            }
            Entry::Group6(digits) => choose(digits.len(), 3),
            Entry::Bets(bets) => bets.len() as i64,
            Entry::Picks(picks) => picks.len() as i64,
        }
    }

    /// Whether a settled result hit this game's jackpot: one award per
    /// winning ticket, regardless of its stake count. Only the pooled-style
    /// draws (SSQ/DLT/TOTO/六码 first prize) have one; Happy8, 福彩3D and 特码
    /// pay their fixed table only.
    pub fn awards_jackpot(&self, prize: i64, tier: i16) -> bool {
        prize > 0
            && match self {
                Entry::Ssq { .. } | Entry::Dlt { .. } | Entry::Toto { .. } | Entry::Six(_) => {
                    tier == 1
                }
                Entry::Happy8 { .. }
                | Entry::Special(_)
                | Entry::Straight(_)
                | Entry::Group3(_)
                | Entry::Group6(_)
                | Entry::Bets(_)
                | Entry::Picks(_) => false,
            }
    }

    /// Extra beans for a jackpot ticket: [`JACKPOT_BONUS_FACTOR`] × ONE
    /// top-tier stake prize at this ticket's multiplier (never a multiple of a
    /// compound ticket's whole payout). `Some(0)` when the result is not a
    /// jackpot; `None` on overflow.
    pub fn jackpot_bonus(&self, multiplier: i64, prize: i64, tier: i16) -> Option<i64> {
        if !self.awards_jackpot(prize, tier) {
            return Some(0);
        }
        let top = match self {
            Entry::Ssq { .. } => SSQ_PRIZE[1],
            Entry::Dlt { .. } => DLT_PRIZE[1],
            Entry::Toto { .. } | Entry::Six(_) => TOTO_PRIZE[1],
            Entry::Happy8 { .. }
            | Entry::Special(_)
            | Entry::Straight(_)
            | Entry::Group3(_)
            | Entry::Group6(_)
            | Entry::Bets(_)
            | Entry::Picks(_) => return Some(0),
        };
        top.checked_mul(multiplier)?
            .checked_mul(JACKPOT_BONUS_FACTOR)
    }

    /// Prize in beans and tier for `multiplier` × this ticket. `None` when
    /// the stored draw does not fit the game (never for rows the draw loop
    /// wrote) or the multiplier is out of range.
    pub fn prize(
        &self,
        multiplier: i64,
        numbers: &[i16],
        bonus: Option<i16>,
        bonus_numbers: &[i16],
    ) -> Option<(i64, i16)> {
        if !(1..=ticket_limit_for_unit(1)).contains(&multiplier) {
            return None;
        }
        let (per_multiplier, tier) = match self {
            Entry::Ssq { red, blue } => {
                if numbers.len() != 6 {
                    return None;
                }
                let winning_blue = bonus?;
                let m = red
                    .iter()
                    .filter(|n| numbers.contains(&i16::from(**n)))
                    .count();
                let u = red.len() - m;
                let b = blue.len() as i64;
                let bh = i64::from(blue.contains(&(winning_blue as u8)));
                let mut total = 0i64;
                let mut tier = 0i16;
                for k in 0..=6usize {
                    let ways = choose(m, k).checked_mul(choose(u, 6 - k))?;
                    if ways == 0 {
                        continue;
                    }
                    let hit = ssq_group(k, true);
                    let miss = ssq_group(k, false);
                    if hit > 0 && bh > 0 {
                        tier = best_tier(tier, hit);
                        total = total.checked_add(
                            ways.checked_mul(bh.checked_mul(SSQ_PRIZE[hit as usize])?)?,
                        )?;
                    }
                    if miss > 0 && b - bh > 0 {
                        tier = best_tier(tier, miss);
                        total = total.checked_add(
                            ways.checked_mul((b - bh).checked_mul(SSQ_PRIZE[miss as usize])?)?,
                        )?;
                    }
                }
                (total, tier)
            }
            Entry::Dlt { front, back } => {
                if bonus.is_some()
                    || !valid_distinct_draw(numbers, 5, DLT_FRONT_MAX)
                    || !valid_distinct_draw(bonus_numbers, 2, DLT_BACK_MAX)
                {
                    return None;
                }
                let front_hits = front
                    .iter()
                    .filter(|n| numbers.contains(&i16::from(**n)))
                    .count();
                let back_hits = back
                    .iter()
                    .filter(|n| bonus_numbers.contains(&i16::from(**n)))
                    .count();
                let mut total = 0i64;
                let mut tier = 0i16;
                // Count every 5+2 subset, including lower-tier wins on the
                // same compound ticket. Selecting more numbers never turns
                // the ticket into a single top-tier payout.
                for f in 0..=5usize {
                    let front_ways = choose(front_hits, f)
                        .checked_mul(choose(front.len() - front_hits, 5 - f))?;
                    if front_ways == 0 {
                        continue;
                    }
                    for b in 0..=2usize {
                        let ways = front_ways
                            .checked_mul(choose(back_hits, b))?
                            .checked_mul(choose(back.len() - back_hits, 2 - b))?;
                        let group = dlt_group(f, b);
                        if ways > 0 && group > 0 {
                            tier = best_tier(tier, group);
                            total =
                                total.checked_add(ways.checked_mul(DLT_PRIZE[group as usize])?)?;
                        }
                    }
                }
                (total, tier)
            }
            Entry::Special(picks) => {
                if numbers.len() != 6 {
                    return None;
                }
                if picks.contains(&(bonus? as u8)) {
                    (MARKSIX_SPECIAL, MARKSIX_SPECIAL_TIER)
                } else {
                    (0, 0)
                }
            }
            Entry::Toto { numbers: picks } | Entry::Six(picks) => {
                if numbers.len() != 6 {
                    return None;
                }
                let additional = bonus?;
                let m = picks
                    .iter()
                    .filter(|n| numbers.contains(&i16::from(**n)))
                    .count();
                let a = usize::from(picks.contains(&(additional as u8)));
                let u = picks.len() - m - a;
                let mut total = 0i64;
                let mut tier = 0i16;
                for k in 0..=6usize {
                    for j in 0..=a {
                        if k + j > 6 {
                            continue;
                        }
                        let ways = choose(m, k)
                            .checked_mul(choose(a, j))?
                            .checked_mul(choose(u, 6 - k - j))?;
                        if ways == 0 {
                            continue;
                        }
                        let group = toto_group(k, j == 1);
                        if group > 0 {
                            tier = best_tier(tier, group);
                            total =
                                total.checked_add(ways.checked_mul(TOTO_PRIZE[group as usize])?)?;
                        }
                    }
                }
                (total, tier)
            }
            Entry::Happy8 { numbers: picks } => {
                if numbers.len() != HAPPY8_DRAW {
                    return None;
                }
                let hits = picks
                    .iter()
                    .filter(|n| numbers.contains(&i16::from(**n)))
                    .count();
                (happy8_prize(picks.len(), hits), hits as i16)
            }
            Entry::Straight(sets) => {
                if numbers.len() != 3 {
                    return None;
                }
                let won = sets
                    .iter()
                    .zip(numbers)
                    .all(|(set, digit)| set.contains(&(*digit as u8)));
                let prize = if won { FC3D_STRAIGHT } else { 0 };
                (prize, i16::from(won))
            }
            Entry::Group3(digits) => {
                if numbers.len() != 3 {
                    return None;
                }
                let (a, b, c) = (numbers[0], numbers[1], numbers[2]);
                let distinct = [a, b, c]
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                let won = distinct == 2 && numbers.iter().all(|d| digits.contains(&(*d as u8)));
                let prize = if won { FC3D_GROUP3 } else { 0 };
                (prize, i16::from(won))
            }
            Entry::Group6(digits) => {
                if numbers.len() != 3 {
                    return None;
                }
                let distinct = numbers
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len();
                let won = distinct == 3 && numbers.iter().all(|d| digits.contains(&(*d as u8)));
                let prize = if won { FC3D_GROUP6 } else { 0 };
                (prize, i16::from(won))
            }
            Entry::Bets(bets) => {
                let digits = <[i16; 3]>::try_from(numbers).ok()?;
                // The ticket's tier is that of its biggest win; refunds alone
                // are [`REFUND_TIER`].
                let (mut total, mut best, mut refunded) = (0i64, (0i64, 0i16), false);
                for bet in bets {
                    match bet.outcome(digits) {
                        Outcome::Lose => {}
                        Outcome::Refund => {
                            total += MIAOMIAO_UNIT;
                            refunded = true;
                        }
                        Outcome::Win => {
                            let (prize, tier) = bet.prize();
                            total += prize;
                            if prize > best.0 {
                                best = (prize, tier);
                            }
                        }
                    }
                }
                let tier = if best.1 > 0 {
                    best.1
                } else if refunded {
                    REFUND_TIER
                } else {
                    0
                };
                (total, tier)
            }
            Entry::Picks(picks) => {
                let digits = <[i16; 3]>::try_from(numbers).ok()?;
                picks
                    .iter()
                    .filter(|pick| pick.wins(digits))
                    .map(|pick| pick.prize())
                    .fold((0, 0), |(total, best), (prize, tier)| {
                        (total + prize, best_tier(best, tier))
                    })
            }
        };
        Some((per_multiplier.checked_mul(multiplier)?, tier))
    }
}

/// Lower non-zero group wins; 0 means no prize yet.
fn best_tier(current: i16, group: i16) -> i16 {
    if current == 0 || group < current {
        group
    } else {
        current
    }
}

fn valid_distinct_draw(numbers: &[i16], count: usize, max: u8) -> bool {
    numbers.len() == count
        && numbers
            .iter()
            .enumerate()
            .all(|(i, n)| (1..=i16::from(max)).contains(n) && !numbers[..i].contains(n))
}

/// 2026 seven-tier basic DLT rules for one 5+2 stake (no additional bet).
fn dlt_group(front: usize, back: usize) -> i16 {
    match (front, back) {
        (5, 2) => 1,
        (5, 1) => 2,
        (5, 0) | (4, 2) => 3,
        (4, 1) => 4,
        (4, 0) | (3, 2) => 5,
        (3, 1) | (2, 2) => 6,
        (3, 0) | (2, 1) | (1, 2) | (0, 2) => 7,
        _ => 0,
    }
}

/// Today's `prizeGroup` for a single 6+1 注 with `k` red matches.
fn ssq_group(k: usize, blue_hit: bool) -> i16 {
    match (k, blue_hit) {
        (6, true) => 1,
        (6, false) => 2,
        (5, true) => 3,
        (5, false) | (4, true) => 4,
        (4, false) | (3, true) => 5,
        (_, true) => 6,
        _ => 0,
    }
}

/// Today's `prizeGroup` for a single 6-number 注 with `k` matches.
fn toto_group(k: usize, additional: bool) -> i16 {
    match (k, additional) {
        (6, _) => 1,
        (5, true) => 2,
        (5, false) => 3,
        (4, true) => 4,
        (4, false) => 5,
        (3, true) => 6,
        (3, false) => 7,
        _ => 0,
    }
}

/// C(n, k) for the small sizes a ticket can have.
pub fn choose(n: usize, k: usize) -> i64 {
    if k > n {
        return 0;
    }
    let k = k.min(n - k);
    let mut result = 1i64;
    for i in 0..k {
        result = result * (n - i) as i64 / (i as i64 + 1);
    }
    result
}

/// A purchase when nothing is on sale opens a period that draws this long
/// after it (the countdown every buyer sees).
pub const COUNTDOWN_MS: i64 = 3_000;
/// 封盘: sales close this long before the draw; a later purchase opens the
/// next period. No external publication is needed to draw.
pub const CLOSE_MS: i64 = 1_000;
/// Period labels and report days use Singapore time.
pub const SGT_OFFSET_SECS: i32 = 8 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Game {
    Ssq,
    Dlt,
    Toto,
    Marksix,
    Happy8,
    Fucai3d,
    Miaomiao,
    Scratch,
}

impl Game {
    /// Ticket limit per player for both a purchase and a draw.
    pub fn ticket_limit(self) -> usize {
        match self {
            Game::Happy8 => 1_000,
            _ => 100,
        }
    }

    pub const ALL: [Game; 8] = [
        Game::Ssq,
        Game::Dlt,
        Game::Toto,
        Game::Marksix,
        Game::Happy8,
        Game::Fucai3d,
        Game::Miaomiao,
        Game::Scratch,
    ];
    /// The drawn number games, in draw-loop order.
    pub const DRAWN: [Game; 7] = [
        Game::Happy8,
        Game::Fucai3d,
        Game::Miaomiao,
        Game::Ssq,
        Game::Dlt,
        Game::Toto,
        Game::Marksix,
    ];

    pub fn parse(name: &str) -> Option<Game> {
        Some(match name {
            "ssq" => Game::Ssq,
            "dlt" => Game::Dlt,
            "toto" => Game::Toto,
            "marksix" => Game::Marksix,
            "happy8" => Game::Happy8,
            "fucai3d" => Game::Fucai3d,
            "miaomiao" => Game::Miaomiao,
            "scratch" => Game::Scratch,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Game::Ssq => "ssq",
            Game::Dlt => "dlt",
            Game::Toto => "toto",
            Game::Marksix => "marksix",
            Game::Happy8 => "happy8",
            Game::Fucai3d => "fucai3d",
            Game::Miaomiao => "miaomiao",
            Game::Scratch => "scratch",
        }
    }
    /// Beans per 注 (scratch: per card): the smallest price at which every
    /// prize tier is a whole number of beans.
    pub fn unit(self) -> i64 {
        match self {
            Game::Ssq | Game::Dlt | Game::Happy8 | Game::Fucai3d => 2,
            Game::Miaomiao => MIAOMIAO_UNIT,
            Game::Toto | Game::Marksix => 1,
            Game::Scratch => crate::scratch::COST,
        }
    }
    /// Highest multiplier a manual purchase may choose; ALL-IN groups its own.
    pub fn manual_multiplier(self) -> i64 {
        match self {
            Game::Miaomiao => MAX_MULTIPLIER,
            _ => 1,
        }
    }
    pub fn ticket_multiplier_limit(self, unit: i64) -> i64 {
        self.manual_multiplier().max(ticket_limit_for_unit(unit))
    }
    pub fn valid_all_in_groups(self, groups: i64, copies: i64) -> bool {
        groups == copies.min(MAX_ALL_IN_GROUPS as i64) || (self == Game::Miaomiao && groups == 1)
    }
    /// The number games (every game but scratch) draw on a shared schedule.
    pub fn drawn(self) -> bool {
        self != Game::Scratch
    }
}

/// One drawn period. Its id is its draw time (Unix ms): a purchase when no
/// period of the game is on sale opens `id = bought_at + COUNTDOWN_MS`.
#[derive(Debug, Clone)]
pub struct Period {
    pub id: i64,
    pub opens_ms: i64,
    pub closes_ms: i64,
    pub draw_ms: i64,
    pub label: String,
}

impl Period {
    /// The period a purchase at `now_ms` opens when nothing is on sale.
    pub fn opened_at(now_ms: i64) -> Option<Period> {
        Self::of(now_ms.checked_add(COUNTDOWN_MS)?)
    }
    pub fn of(id: i64) -> Option<Period> {
        Some(Period {
            id,
            opens_ms: id.checked_sub(COUNTDOWN_MS)?,
            closes_ms: id.checked_sub(CLOSE_MS)?,
            draw_ms: id,
            label: label(id),
        })
    }
}

/// `YYYYMMDD-HHMMSS`: the SGT time of the draw. A game's periods draw at
/// least `COUNTDOWN_MS - CLOSE_MS` apart, so the label is unique per game.
pub fn label(draw_ms: i64) -> String {
    let sgt = sgt();
    sgt.timestamp_millis_opt(draw_ms)
        .single()
        .unwrap_or_else(|| {
            sgt.timestamp_millis_opt(0)
                .single()
                .expect("epoch is representable")
        })
        .format("%Y%m%d-%H%M%S")
        .to_string()
}

pub fn sgt() -> FixedOffset {
    FixedOffset::east_opt(SGT_OFFSET_SECS).expect("Singapore UTC offset is valid")
}

/// A random server seed is committed in the hall before a purchase opens
/// the period. Its game-specific commitment is public, the seed is not.
pub const PROTOCOL: &str = "bluffking-lottery-local-v6-instant";
pub const ARCHIVE_PROTOCOL: &str = "bluffking-lottery-drand-v5-instant";

pub fn known_protocol(protocol: &str) -> bool {
    matches!(protocol, PROTOCOL | ARCHIVE_PROTOCOL)
}

pub fn seed_commitment(game: Game, seed: &[u8; 32]) -> String {
    hex::encode(sha256_fields(&[
        b"bluffking-lottery-server-v1",
        game.as_str().as_bytes(),
        seed,
    ]))
}

/// A purchase request carries a random UUID generated on the buyer's device.
/// Only its domain-separated hash is published, once per distinct UUID.
pub fn player_seed(request_id: &str) -> Result<String, String> {
    if !receipt_uuid(request_id) {
        return Err("invalid lottery client UUID".into());
    }
    Ok(hex::encode(sha256_fields(&[
        b"bluffking-lottery-player-v1",
        request_id.to_ascii_lowercase().as_bytes(),
    ])))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Source {
    Local {
        seed_commitment: String,
    },
    /// Already issued, immutable public receipts. Replay never requests a pulse.
    Archived {
        chain_hash: String,
        beacon_round: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Plan {
    pub protocol: String,
    pub game: String,
    pub period: i64,
    pub draw_at_ms: i64,
    pub closes_at_ms: i64,
    #[serde(flatten)]
    pub source: Source,
    pub commitment: String,
}

impl Plan {
    pub fn new(game: Game, period: i64, seed: &[u8; 32]) -> Result<Self, String> {
        Self::derive(
            game,
            period,
            Source::Local {
                seed_commitment: seed_commitment(game, seed),
            },
        )
    }

    fn derive(game: Game, period: i64, source: Source) -> Result<Self, String> {
        if !game.drawn() {
            return Err("not a drawn lottery".into());
        }
        let draw_at_ms = period;
        let closes_at_ms = draw_at_ms.checked_sub(CLOSE_MS).ok_or("period overflow")?;
        let (protocol, commitment) = match &source {
            Source::Local { seed_commitment } => (
                PROTOCOL,
                sha256_fields(&[
                    PROTOCOL.as_bytes(),
                    game.as_str().as_bytes(),
                    &period.to_be_bytes(),
                    &draw_at_ms.to_be_bytes(),
                    &closes_at_ms.to_be_bytes(),
                    &seed_bytes(seed_commitment)?,
                ]),
            ),
            Source::Archived {
                chain_hash,
                beacon_round,
            } => {
                if chain_hash != crate::beacon::CHAIN_HASH
                    || *beacon_round != crate::beacon::round_at_or_after(draw_at_ms)?
                {
                    return Err("invalid archived lottery schedule".into());
                }
                (
                    ARCHIVE_PROTOCOL,
                    sha256_fields(&[
                        ARCHIVE_PROTOCOL.as_bytes(),
                        game.as_str().as_bytes(),
                        &period.to_be_bytes(),
                        &draw_at_ms.to_be_bytes(),
                        &closes_at_ms.to_be_bytes(),
                        chain_hash.as_bytes(),
                        &beacon_round.to_be_bytes(),
                    ]),
                )
            }
        };
        Ok(Self {
            protocol: protocol.into(),
            game: game.as_str().into(),
            period,
            draw_at_ms,
            closes_at_ms,
            source,
            commitment: hex::encode(commitment),
        })
    }

    pub fn validate(&self) -> Result<Game, String> {
        let game = Game::parse(&self.game).ok_or("unknown lottery game")?;
        if *self != Self::derive(game, self.period, self.source.clone())? {
            return Err("plan does not match the fixed public schedule and protocol".into());
        }
        Ok(game)
    }

    /// Use the accepted plan's own protocol for saved ticket windows and labels.
    pub fn sales_opens_at_ms(&self) -> Result<i64, String> {
        self.validate()?;
        self.draw_at_ms
            .checked_sub(COUNTDOWN_MS)
            .ok_or_else(|| "sales window overflow".into())
    }

    pub fn label(&self) -> Result<String, String> {
        self.validate()?;
        Ok(label(self.draw_at_ms))
    }
}

pub const PURCHASE_RECEIPT_KIND: &str = "bluffking-lottery-purchase-v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurchasedTicket {
    pub id: String,
    pub entry: Value,
    pub stakes: i64,
    pub multiplier: i64,
    pub cost: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PurchaseReceipt {
    pub kind: String,
    pub purchase_id: String,
    pub accepted_at_ms: i64,
    /// Signed contribution of this purchase. Archived external-source draws
    /// had no player input and their immutable receipt omits this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_seed: Option<String>,
    pub plan: Plan,
    pub charged: i64,
    pub tickets: Vec<PurchasedTicket>,
}

impl PurchaseReceipt {
    pub fn verify(
        evidence: &crate::evidence::SignedEvidence,
        trusted_key: &str,
    ) -> Result<Self, String> {
        let receipt: Self = evidence.verify(trusted_key)?;
        let game = receipt.plan.validate()?;
        match (&receipt.plan.source, receipt.player_seed.as_deref()) {
            (Source::Local { .. }, Some(seed)) => {
                seed_bytes(seed)?;
            }
            (Source::Archived { .. }, None) => {}
            _ => return Err("purchase contribution does not match the draw protocol".into()),
        }
        if receipt.kind != PURCHASE_RECEIPT_KIND
            || !receipt_uuid(&receipt.purchase_id)
            || receipt.accepted_at_ms < receipt.plan.sales_opens_at_ms()?
            || receipt.accepted_at_ms >= receipt.plan.closes_at_ms
            || receipt.tickets.is_empty()
            || receipt.tickets.len() > game.ticket_limit()
        {
            return Err("invalid lottery purchase receipt".into());
        }
        let mut ids = std::collections::HashSet::new();
        let mut charged = 0i64;
        for ticket in &receipt.tickets {
            let entry = Entry::from_stored(game, &ticket.entry).ok_or("invalid receipt entry")?;
            if !receipt_uuid(&ticket.id)
                || !ids.insert(&ticket.id)
                || ticket.entry != entry.to_value()
                || entry.stakes() != ticket.stakes
                || !(1..=game.ticket_multiplier_limit(entry.unit(game)))
                    .contains(&ticket.multiplier)
                || ticket.cost != ticket.stakes * ticket.multiplier * entry.unit(game)
            {
                return Err("invalid ticket in lottery purchase receipt".into());
            }
            charged += ticket.cost;
        }
        if charged != receipt.charged {
            return Err("invalid total in lottery purchase receipt".into());
        }
        Ok(receipt)
    }
}

fn receipt_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
        && value != "00000000-0000-0000-0000-000000000000"
}

#[cfg(test)]
#[test]
fn signed_purchase_receipt_checks_time_tickets_and_key() {
    let signer = crate::evidence::EvidenceSigner::new(&[82; 32]);
    let plan = Plan::new(Game::Toto, 1_781_234_567_000, &[7; 32]).unwrap();
    let mut receipt = PurchaseReceipt {
        kind: PURCHASE_RECEIPT_KIND.into(),
        purchase_id: "b1a08a38-2cf7-4b6b-9781-f2de12586b45".into(),
        accepted_at_ms: plan.closes_at_ms - 1,
        player_seed: Some("1a".repeat(32)),
        plan,
        charged: 1,
        tickets: vec![PurchasedTicket {
            id: "f7a08a38-2cf7-4b6b-9781-f2de12586b99".into(),
            entry: json!({ "numbers": [1, 2, 3, 4, 5, 6] }),
            stakes: 1,
            multiplier: 1,
            cost: 1,
        }],
    };
    let key = signer.public_key();
    let signed = signer.sign(&receipt).unwrap();
    assert_eq!(PurchaseReceipt::verify(&signed, &key).unwrap(), receipt);
    assert!(PurchaseReceipt::verify(&signed, &hex::encode([83; 32])).is_err());

    receipt.accepted_at_ms = receipt.plan.closes_at_ms;
    assert!(PurchaseReceipt::verify(&signer.sign(&receipt).unwrap(), &key).is_err());
    receipt.accepted_at_ms -= 1;
    receipt.tickets[0].cost = 2;
    assert!(PurchaseReceipt::verify(&signer.sign(&receipt).unwrap(), &key).is_err());
}

/// Partial Fisher-Yates with rejection sampling through Entropy::below. TOTO
/// and 六合彩 preserve the seventh sampled ball as the additional number before sorting.
fn sample(entropy: &mut Entropy, max: u8, count: usize, sorted: bool) -> Vec<i16> {
    let mut balls: Vec<i16> = (1..=i16::from(max)).collect();
    for i in 0..count {
        let j = i + entropy.below((balls.len() - i) as u64) as usize;
        balls.swap(i, j);
    }
    balls.truncate(count);
    if sorted {
        balls.sort_unstable();
    }
    balls
}

/// The exact deterministic sampler used by production and the offline verifier.
pub fn draw(game: Game, entropy: &mut Entropy) -> (Vec<i16>, Option<i16>, Vec<i16>) {
    match game {
        Game::Ssq => (
            sample(entropy, SSQ_RED_MAX, 6, true),
            Some(entropy.below(u64::from(SSQ_BLUE_MAX)) as i16 + 1),
            Vec::new(),
        ),
        Game::Dlt => (
            sample(entropy, DLT_FRONT_MAX, 5, true),
            None,
            sample(entropy, DLT_BACK_MAX, 2, true),
        ),
        Game::Toto | Game::Marksix => {
            let seven = sample(entropy, TOTO_MAX, 7, false);
            let mut winning = seven[..6].to_vec();
            winning.sort_unstable();
            (winning, Some(seven[6]), Vec::new())
        }
        Game::Happy8 => (
            sample(entropy, HAPPY8_MAX, HAPPY8_DRAW, true),
            None,
            Vec::new(),
        ),
        Game::Fucai3d | Game::Miaomiao => (
            (0..3).map(|_| entropy.below(10) as i16).collect(),
            None,
            Vec::new(),
        ),
        Game::Scratch => (Vec::new(), None, Vec::new()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Disclosure {
    Local {
        server_seed: String,
        player_seeds: Vec<String>,
    },
    Archived {
        beacon: crate::beacon::Beacon,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrawProof {
    pub kind: String,
    pub plan: Plan,
    #[serde(flatten)]
    pub disclosure: Disclosure,
    pub numbers: Vec<i16>,
    pub bonus: Option<i16>,
    pub bonus_numbers: Vec<i16>,
}

impl DrawProof {
    pub fn new(plan: Plan, server_seed: String, player_seeds: Vec<String>) -> Result<Self, String> {
        Self::derive(
            plan,
            Disclosure::Local {
                server_seed,
                player_seeds,
            },
        )
    }

    fn derive(plan: Plan, disclosure: Disclosure) -> Result<Self, String> {
        let game = plan.validate()?;
        let seed = match (&plan.source, &disclosure) {
            (
                Source::Local {
                    seed_commitment: expected,
                },
                Disclosure::Local {
                    server_seed,
                    player_seeds,
                },
            ) => {
                let secret = seed_bytes(server_seed)?;
                if seed_commitment(game, &secret) != *expected {
                    return Err("server seed differs from the announced commitment".into());
                }
                if !player_seeds.windows(2).all(|pair| pair[0] < pair[1]) {
                    return Err("lottery player seeds must be sorted and distinct".into());
                }
                let players = player_seeds
                    .iter()
                    .map(|s| seed_bytes(s))
                    .collect::<Result<Vec<_>, _>>()?;
                // Period timestamps are picked on admission. Excluding them, stake
                // amounts and ticket selections leaves no timing knob for the draw.
                let mut fields: Vec<&[u8]> = vec![
                    b"bluffking-lottery-entropy-v2",
                    game.as_str().as_bytes(),
                    &secret,
                ];
                fields.extend(players.iter().map(|s| s.as_slice()));
                sha256_fields(&fields)
            }
            (Source::Archived { beacon_round, .. }, Disclosure::Archived { beacon })
                if beacon.round == *beacon_round =>
            {
                sha256_fields(&[
                    b"bluffking-lottery-entropy-v1",
                    plan.commitment.as_bytes(),
                    &crate::beacon::verify(beacon)?,
                ])
            }
            _ => return Err("lottery disclosure differs from the announced source".into()),
        };
        let (numbers, bonus, bonus_numbers) = draw(game, &mut Entropy::new(seed));
        Ok(Self {
            kind: "lottery".into(),
            plan,
            disclosure,
            numbers,
            bonus,
            bonus_numbers,
        })
    }
}

/// Replay a draw, then optionally recompute one saved ticket's stakes, cost and
/// credited prize. A server-supplied receipt alone cannot prove when it was seen.
pub fn verify(value: &Value) -> Result<Value, String> {
    let mut draw_value = value.clone();
    let ticket = draw_value
        .as_object_mut()
        .ok_or("proof must be an object")?
        .remove("ticket");
    let proof: DrawProof =
        serde_json::from_value(draw_value).map_err(|_| "invalid lottery proof")?;
    if proof.kind != "lottery" {
        return Err("not a lottery proof".into());
    }
    let expected = DrawProof::derive(proof.plan.clone(), proof.disclosure.clone())?;
    if proof.numbers != expected.numbers
        || proof.bonus != expected.bonus
        || proof.bonus_numbers != expected.bonus_numbers
    {
        return Err("winning numbers do not match the disclosed inputs".into());
    }
    let game = proof.plan.validate()?;
    let mut receipt_result = Value::Null;
    if let Some(ticket) = ticket {
        let plan: Plan = serde_json::from_value(ticket["proof_plan"].clone())
            .map_err(|_| "ticket has no accepted plan")?;
        if plan != proof.plan || ticket["period"].as_i64() != Some(plan.period) {
            return Err("ticket was accepted for a different plan or period".into());
        }
        if let Disclosure::Local { player_seeds, .. } = &proof.disclosure {
            let seed = ticket["player_seed"]
                .as_str()
                .ok_or("missing ticket contribution")?;
            if player_seeds
                .binary_search_by(|s| s.as_str().cmp(seed))
                .is_err()
            {
                return Err("ticket contribution missing from the draw".into());
            }
        }
        let bought_at_ms = ticket["bought_at_ms"]
            .as_i64()
            .ok_or("missing ticket purchase time")?;
        let opens_at_ms = plan.sales_opens_at_ms()?;
        if !(opens_at_ms..plan.closes_at_ms).contains(&bought_at_ms) {
            return Err("ticket purchase time is outside the published sales window".into());
        }
        let entry = Entry::from_stored(game, &ticket["entry"]).ok_or("invalid ticket entry")?;
        if entry.to_value() != ticket["entry"] {
            return Err("ticket entry is not normalized".into());
        }
        let multiplier = ticket["multiplier"]
            .as_i64()
            .filter(|m| (1..=game.ticket_multiplier_limit(entry.unit(game))).contains(m))
            .ok_or("invalid ticket multiplier")?;
        let cost = entry
            .stakes()
            .checked_mul(entry.unit(game))
            .and_then(|n| n.checked_mul(multiplier))
            .ok_or("ticket cost overflow")?;
        if ticket["stakes"].as_i64() != Some(entry.stakes())
            || ticket["cost"].as_i64() != Some(cost)
        {
            return Err("ticket stakes or cost mismatch".into());
        }
        let (prize, tier) = entry
            .prize(
                multiplier,
                &proof.numbers,
                proof.bonus,
                &proof.bonus_numbers,
            )
            .ok_or("cannot calculate prize")?;
        let settled = ticket["settled"]
            .as_bool()
            .ok_or("missing ticket settlement state")?;
        if settled
            && (ticket["prize"].as_i64() != Some(prize)
                || ticket["tier"].as_i64() != Some(i64::from(tier)))
        {
            return Err("credited ticket prize or tier mismatch".into());
        }
        if !settled && (!ticket["prize"].is_null() || !ticket["tier"].is_null()) {
            return Err("unsettled ticket claims a credited prize".into());
        }
        let jackpot = settled && entry.awards_jackpot(prize, tier);
        let expected_bonus = entry
            .jackpot_bonus(multiplier, prize, tier)
            .ok_or("jackpot bonus overflow")?;
        let bonus = &ticket["jackpot_bonus"];
        if jackpot {
            if bonus.as_i64() != Some(expected_bonus) {
                return Err("jackpot bonus mismatch".into());
            }
        } else if !bonus.is_null() {
            return Err("ticket claims an unearned jackpot bonus".into());
        }
        let credited_bonus = if jackpot { expected_bonus } else { 0 };
        receipt_result = json!({ "stakes": entry.stakes(), "cost": cost, "prize": prize, "tier": tier,
            "jackpot_bonus": credited_bonus, "settled": settled, "credited_prize_checked": settled });
    }
    Ok(
        json!({ "kind": "lottery", "valid": true, "game": game.as_str(), "period": proof.plan.period,
        "commitment": proof.plan.commitment, "numbers": proof.numbers, "bonus": proof.bonus,
        "bonus_numbers": proof.bonus_numbers, "ticket": receipt_result,
        "publication": "compare with the plan saved with the purchase receipt, before the draw; this file alone does not prove publication time" }),
    )
}

#[test]
fn lottery_miaomiao_capped_all_in_settles_win_refund_and_loss() {
    let entry = Entry::parse(Game::Miaomiao, &json!({"bets":["big"]})).unwrap();
    let multiplier = ticket_limit_for_unit(MIAOMIAO_UNIT);
    assert_eq!(multiplier, 500_000);
    for (digits, expected) in [
        ([9, 8, 7], 21_000_000),
        ([7, 6, 1], 10_000_000),
        ([1, 2, 3], 0),
    ] {
        assert_eq!(
            entry.prize(multiplier, &digits, None, &[]).unwrap().0,
            expected
        );
    }
}
