//! Single-zero roulette (轮盘): the rules only; [`super`] plays it.
use draw_games::{
    proof::Entropy,
    roulette::{self, Wager, MAX_BET},
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{Outcome, Refusal, SoloGame, Stake};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spin {
    wagers: Vec<Wager>,
    #[serde(default)]
    expected_balance: Option<i64>,
}

pub struct Roulette;

impl SoloGame for Roulette {
    const ID: &'static str = "roulette";
    const FAIR_DRAW: bool = true;
    type Play = Spin;

    fn stake(play: &Spin) -> Result<Stake, Refusal> {
        match roulette::stake(&play.wagers) {
            Some(amount)
                if play
                    .expected_balance
                    .is_none_or(|seen| amount == seen.min(MAX_BET)) =>
            {
                Ok(Stake {
                    amount,
                    all_in: play.expected_balance,
                })
            }
            _ => Err(Refusal::invalid("invalid_bet")),
        }
    }

    fn same_play(play: &Spin, meta: &Value) -> bool {
        serde_json::from_value::<Vec<Wager>>(meta["wagers"].clone())
            .is_ok_and(|wagers| wagers == play.wagers)
    }

    fn committed_draw(
        play: &Spin,
        stake: i64,
        _: Option<&Value>,
        entropy: &mut Entropy,
    ) -> Result<Outcome, Refusal> {
        let result =
            roulette::settle(&play.wagers, entropy).map_err(|_| Refusal::invalid("invalid_bet"))?;
        let payout = result["payout"].as_i64().expect("roulette payout");
        Ok(Outcome::paid(payout, stake, result))
    }

    fn reply(meta: &Value, balance: i64) -> Value {
        json!({"request_id": meta["request_id"], "wagers": meta["wagers"], "number": meta["number"],
            "bet": meta["bet"], "payout": meta["payout"], "balance": balance})
    }

    fn profile() -> Value {
        json!({"max_bet": MAX_BET})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use draw_games::roulette::Selection;

    #[test]
    fn all_in_obeys_round_limit() {
        let stake = |amount, expected_balance| {
            Roulette::stake(&Spin {
                wagers: vec![Wager {
                    selection: Selection::Red {},
                    amount,
                }],
                expected_balance,
            })
        };

        assert!(stake(MAX_BET + 1, None).is_err());
        assert!(stake(MAX_BET + 1, Some(MAX_BET + 1)).is_err());
        assert!(stake(MAX_BET - 1, Some(MAX_BET + 1)).is_err());
        for (amount, expected) in [
            (MAX_BET - 1, MAX_BET - 1),
            (MAX_BET, MAX_BET),
            (MAX_BET, MAX_BET + 1),
        ] {
            assert!(matches!(
                stake(amount, Some(expected)),
                Ok(Stake { amount: a, all_in: Some(b) }) if a == amount && b == expected
            ));
        }
    }
}
