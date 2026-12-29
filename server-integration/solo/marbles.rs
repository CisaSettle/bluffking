//! 弹珠机 (marble machine): 1–100 marbles fall through twelve rows of pins.
use draw_games::{
    marbles::{self, Play as Launch},
    proof::Entropy,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{Outcome, Refusal, SoloGame, Stake};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Play {
    play: Launch,
    /// 梭哈: the spendable balance the player saw.
    #[serde(default)]
    expected_balance: Option<i64>,
}

pub struct Marbles;

impl SoloGame for Marbles {
    const ID: &'static str = "marbles";
    const FAIR_DRAW: bool = true;
    type Play = Play;

    fn stake(play: &Play) -> Result<Stake, Refusal> {
        let all_in = play.expected_balance;
        marbles::stake(&play.play)
            .filter(|&amount| {
                all_in.is_none_or(|seen| amount == marbles::all_in(seen, play.play.marbles))
            })
            .map(|amount| Stake { amount, all_in })
            .ok_or(Refusal::invalid("invalid_bet"))
    }
    fn same_play(play: &Play, meta: &Value) -> bool {
        Launch::deserialize(&meta["play"]).is_ok_and(|launch| launch == play.play)
    }
    fn committed_draw(
        play: &Play,
        bet: i64,
        _: Option<&Value>,
        entropy: &mut Entropy,
    ) -> Result<Outcome, Refusal> {
        let result =
            marbles::settle(&play.play, entropy).map_err(|_| Refusal::invalid("invalid_bet"))?;
        let payout = result["payout"].as_i64().expect("marbles payout");
        Ok(Outcome::paid(payout, bet, result))
    }
    fn reply(meta: &Value, balance: i64) -> Value {
        json!({
            "request_id": meta["request_id"],
            "play": meta["play"],
            "bet": meta["bet"],
            "paths": meta["paths"],
            "payout": meta["payout"],
            "balance": balance,
        })
    }
}
