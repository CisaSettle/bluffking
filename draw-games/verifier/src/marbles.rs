//! 弹珠机 (marble machine): marbles fall through twelve rows of pins into
//! thirteen pockets. Shared by production and the verifier.
use crate::proof::Entropy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Rows of pins. Every pin sends a marble left or right with equal chance.
pub const ROWS: u32 = 12;
/// Beans per marble come in this step, so a tenth of a bet is whole beans.
pub const BET_STEP: i64 = 10;
/// The most one launch may stake, all marbles together.
pub const MAX_STAKE: i64 = crate::MAX_ALL_IN_BEANS;
/// The most marbles one play may launch, each for the chosen bet. Every marble
/// is drawn and recorded on its own, so this bounds a receipt and its proof.
pub const MAX_MARBLES: i64 = 100;

/// The pocket set, chosen before the launch.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Steady,
    Classic,
    Wild,
}

impl Level {
    /// Tenths of the bet returned (stake included), from the outermost pocket
    /// to the centre one; both sides mirror. Each set returns about 96 %.
    const fn pockets(self) -> [i64; 7] {
        match self {
            Self::Steady => [100, 30, 16, 13, 11, 10, 4],
            Self::Classic => [300, 100, 40, 20, 10, 6, 3],
            Self::Wild => [1600, 240, 80, 20, 6, 2, 2],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Play {
    /// Beans per marble, a multiple of [`BET_STEP`].
    pub bet: i64,
    pub marbles: i64,
    pub level: Level,
}

/// Total beans staked, or `None` for a play the machine does not offer.
pub fn stake(play: &Play) -> Option<i64> {
    if !(1..=MAX_MARBLES).contains(&play.marbles)
        || !(BET_STEP..=MAX_STAKE).contains(&play.bet)
        || play.bet % BET_STEP != 0
    {
        return None;
    }
    Some(play.bet * play.marbles).filter(|total| *total <= MAX_STAKE)
}

/// What an all-in stakes from `balance`: the largest equal bet on each of
/// `marbles` within the limit. What the step leaves over stays in the wallet.
pub fn all_in(balance: i64, marbles: i64) -> i64 {
    let unit = BET_STEP * marbles;
    balance.min(MAX_STAKE) / unit * unit
}

/// Beans one marble returns. Bit `row` of `path` is set when the pin in that
/// row sent it right, so the pocket is the number of set bits.
fn pays(play: &Play, path: u64) -> i64 {
    let pocket = path.count_ones();
    let from_edge = pocket.min(ROWS - pocket) as usize;
    play.bet / BET_STEP * play.level.pockets()[from_edge]
}

pub fn settle(play: &Play, entropy: &mut Entropy) -> Result<Value, String> {
    let bet = stake(play).ok_or("Invalid marble-machine stake")?;
    let paths: Vec<u64> = (0..play.marbles)
        .map(|_| entropy.below(1 << ROWS))
        .collect();
    let payout: i64 = paths.iter().map(|&path| pays(play, path)).sum();
    Ok(json!({"play": play, "bet": bet, "paths": paths, "payout": payout}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [Level; 3] = [Level::Steady, Level::Classic, Level::Wild];

    fn play(bet: i64, marbles: i64, level: Level) -> Play {
        Play {
            bet,
            marbles,
            level,
        }
    }

    #[test]
    fn every_level_returns_between_95_and_96_percent() {
        for level in LEVELS {
            // All 4096 paths are equally likely, so this is the exact return.
            let returned: i64 = (0..1 << ROWS).map(|p| pays(&play(10, 1, level), p)).sum();
            let rate = returned as f64 / (10 * (1 << ROWS)) as f64;
            assert!((0.95..0.96).contains(&rate), "{level:?} returns {rate}");
        }
    }

    #[test]
    fn a_play_settles_each_marble_at_its_pocket() {
        let wild = play(50, 1, Level::Wild);
        assert_eq!(pays(&wild, 0), 8000);
        assert_eq!(pays(&wild, (1 << ROWS) - 1), 8000);
        assert_eq!(pays(&wild, 0b1010_1010_1010), 10);

        let three = play(200, 3, Level::Classic);
        let result = settle(&three, &mut Entropy::new([7; 32])).unwrap();
        let paths: Vec<u64> = serde_json::from_value(result["paths"].clone()).unwrap();
        assert_eq!(paths.len(), 3);
        assert_eq!(result["bet"], 600);
        assert_eq!(
            result["payout"],
            paths.iter().map(|&p| pays(&three, p)).sum::<i64>()
        );
    }

    #[test]
    fn only_offered_stakes_are_accepted() {
        assert_eq!(stake(&play(1000, 10, Level::Steady)), Some(10_000));
        assert_eq!(stake(&play(130, 3, Level::Steady)), Some(390));
        assert_eq!(stake(&play(10, 37, Level::Steady)), Some(370));
        assert_eq!(stake(&play(10, MAX_MARBLES, Level::Steady)), Some(1000));
        assert_eq!(stake(&play(MAX_STAKE, 1, Level::Wild)), Some(MAX_STAKE));
        for (bet, marbles) in [
            (0, 1),
            (-10, 1),
            (15, 1),
            (10, 0),
            (10, MAX_MARBLES + 1),
            (10, -1),
            (MAX_STAKE, 3),
            (MAX_STAKE + 10, 1),
            (MAX_STAKE, MAX_MARBLES),
            (i64::MAX - 7, 10),
        ] {
            assert_eq!(stake(&play(bet, marbles, Level::Steady)), None);
        }
    }

    #[test]
    fn an_all_in_is_the_largest_offered_stake() {
        for (balance, marbles, staked) in [
            (98, 1, 90),
            (98, 3, 90),
            (98, 10, 0),
            (1234, 37, 1110),
            (1234, 5, 1200),
            (MAX_STAKE * 9, 1, MAX_STAKE),
            (MAX_STAKE * 9, 3, MAX_STAKE - 10),
        ] {
            assert_eq!(all_in(balance, marbles), staked);
            let bet = staked / marbles;
            assert_eq!(
                stake(&play(bet, marbles, Level::Wild)),
                (staked > 0).then_some(staked)
            );
        }
    }
}
