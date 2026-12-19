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
    fn game_rule_roulette_solo_reply_matches_replayed_spin() {
        use draw_games::proof::{commit, Reveal};

        // Same published round as the verifier's solo receipt example.
        let request_id = "00000000-0000-4000-8000-000000000001";
        let server_seed = "00".repeat(32);
        let reveal = Reveal {
            commitment: commit(Roulette::ID, request_id, &server_seed).unwrap(),
            server_seed,
            client_seed: "01".repeat(32),
        };
        let play = Spin {
            wagers: vec![Wager {
                selection: Selection::Number { value: 12 },
                amount: 2,
            }],
            expected_balance: None,
        };
        let stake = Roulette::stake(&play).unwrap().amount;
        assert_eq!(stake, 2);
        let mut outcome =
            Roulette::committed_draw(&play, stake, None, &mut reveal.entropy().unwrap()).unwrap();
        assert_eq!(outcome.payout, 72);
        assert!(outcome.won);
        let proof = json!({"kind":Roulette::ID, "request_id":request_id, "reveal":reveal, "result":outcome.meta});
        assert_eq!(draw_games::verify(&proof).unwrap(), outcome.meta);
        outcome.meta["request_id"] = json!(request_id);
        assert!(Roulette::same_play(&play, &outcome.meta));
        assert_eq!(
            Roulette::reply(&outcome.meta, 170),
            json!({
                "request_id":request_id, "wagers":play.wagers, "number":12,
                "bet":2, "payout":72, "balance":170
            })
        );
    }

    #[test]
    fn game_rule_roulette_standard_returns_for_all_37_pockets() {
        use Selection::*;
        // Gross returns for a five-bean wager, including the stake.
        for pocket in 0u8..=36 {
            let check = |selection: Selection, expected: i64| {
                let bet = Wager {
                    selection,
                    amount: 5,
                };
                assert_eq!(
                    roulette::payout(std::slice::from_ref(&bet), pocket),
                    expected,
                    "pocket {pocket}, {bet:?}"
                );
            };
            for value in 0..=36 {
                check(Number { value }, if pocket == value { 180 } else { 0 });
            }
            let red = matches!(
                pocket,
                1 | 3 | 5 | 7 | 9 | 12 | 14 | 16 | 18 | 19 | 21 | 23 | 25 | 27 | 30 | 32 | 34 | 36
            );
            check(Red {}, if red { 10 } else { 0 });
            check(Black {}, if pocket != 0 && !red { 10 } else { 0 });
            check(Odd {}, if pocket % 2 == 1 { 10 } else { 0 });
            check(
                Even {},
                if pocket != 0 && pocket.is_multiple_of(2) {
                    10
                } else {
                    0
                },
            );
            check(Low {}, if (1..=18).contains(&pocket) { 10 } else { 0 });
            check(High {}, if pocket >= 19 { 10 } else { 0 });
            for value in 1..=3 {
                let dozen = (12 * value - 11)..=(12 * value);
                let mut column = (value..=36).step_by(3);
                check(
                    Dozen { value },
                    if dozen.contains(&pocket) { 15 } else { 0 },
                );
                check(
                    Column { value },
                    if column.any(|n| n == pocket) { 15 } else { 0 },
                );
            }
        }
    }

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
