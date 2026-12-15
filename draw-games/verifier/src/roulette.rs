//! Single-zero roulette draw and payout, shared by production and the verifier.
//!
//! A `roulette-room` draw commits the server seed before betting opens and
//! folds in the bettors' browser seeds. Its rounds carry the signed evidence
//! chain of [`crate::room_evidence`]: each player can check their own signed
//! acceptance against the roster locked when betting closed, without the
//! shared proof publishing their wagers or account. Rounds settled before the
//! chain existed have no `audit` and replay from the reveal alone.
use crate::evidence::SignedEvidence;
use crate::proof::{dealer_client_seed, Entropy, Reveal};
use crate::room_evidence::{self, Audit, Game, Kinds};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const ROOM_GAME: &str = "roulette-room";
pub const ACCEPTANCE_KIND: &str = "roulette-wager-v1";
pub const RECOVERY_KIND: &str = "roulette-wager-recovery-v1";
pub const ROSTER_KIND: &str = "roulette-roster-v1";
pub const VOID_KIND: &str = "roulette-void-v1";
pub const SETTLEMENT_KIND: &str = "roulette-settled-v1";

/// The room's signed evidence chain. An acceptance signs the bettor's whole
/// wager list; a settlement signs the pocket as `number`.
pub struct Room;
impl Game for Room {
    const KINDS: Kinds = Kinds {
        name: "Roulette",
        room: ROOM_GAME,
        acceptance: ACCEPTANCE_KIND,
        recovery: RECOVERY_KIND,
        roster: ROSTER_KIND,
        void: VOID_KIND,
        settlement: SETTLEMENT_KIND,
        hash_domain: b"bluffking-roulette-evidence-v1",
    };
    type Wager = Vec<Wager>;
    type Outcome = u8;
    fn valid_wager(wagers: &Vec<Wager>) -> bool {
        stake(wagers).is_some()
    }
}

pub type Acceptance = room_evidence::Acceptance<Vec<Wager>>;
pub type Terminal = room_evidence::Terminal<u8>;

/// A round stakes 1..=MAX_BET whole beans in total.
pub const MAX_BET: i64 = 100_000_000;
const MAX_WAGERS: usize = 49;
const RED: [u8; 18] = [
    1, 3, 5, 7, 9, 12, 14, 16, 18, 19, 21, 23, 25, 27, 30, 32, 34, 36,
];

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
// Outside bets are empty struct variants rather than unit variants: serde
// applies `deny_unknown_fields` to an internally tagged variant only when it
// has a body, so `{"kind":"red","value":3}` is refused instead of ignored.
pub enum Selection {
    Number { value: u8 },
    Red {},
    Black {},
    Odd {},
    Even {},
    Low {},
    High {},
    Dozen { value: u8 },
    Column { value: u8 },
}

impl Selection {
    fn valid(&self) -> bool {
        match self {
            Self::Number { value } => *value <= 36,
            Self::Dozen { value } | Self::Column { value } => (1..=3).contains(value),
            _ => true,
        }
    }
    fn multiplier(&self, n: u8) -> i64 {
        if let Self::Number { value } = self {
            return if n == *value { 36 } else { 0 };
        }
        if n == 0 {
            return 0;
        }
        let won = match self {
            Self::Red {} => RED.contains(&n),
            Self::Black {} => !RED.contains(&n),
            Self::Odd {} => n % 2 == 1,
            Self::Even {} => n.is_multiple_of(2),
            Self::Low {} => n <= 18,
            Self::High {} => n >= 19,
            Self::Dozen { value } => (n - 1) / 12 + 1 == *value,
            Self::Column { value } => (n - 1) % 3 + 1 == *value,
            Self::Number { .. } => false,
        };
        if !won {
            0
        } else if matches!(self, Self::Dozen { .. } | Self::Column { .. }) {
            3
        } else {
            2
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Wager {
    pub selection: Selection,
    pub amount: i64,
}

pub fn stake(wagers: &[Wager]) -> Option<i64> {
    if wagers.is_empty()
        || wagers.len() > MAX_WAGERS
        || !wagers.iter().all(|w| w.selection.valid() && w.amount > 0)
    {
        return None;
    }
    let total = wagers
        .iter()
        .try_fold(0i64, |sum, w| sum.checked_add(w.amount))?;
    (1..=MAX_BET).contains(&total).then_some(total)
}

pub fn settle(wagers: &[Wager], entropy: &mut Entropy) -> Result<Value, String> {
    let bet = stake(wagers).ok_or("Invalid roulette wagers")?;
    let number = entropy.below(37) as u8;
    let payout = payout(wagers, number);
    Ok(json!({"wagers": wagers, "number": number, "bet": bet, "payout": payout}))
}

/// Gross return for an admitted wager at one single-zero pocket.
pub fn payout(wagers: &[Wager], number: u8) -> i64 {
    wagers
        .iter()
        .map(|w| w.amount * w.selection.multiplier(number))
        .sum()
}

pub fn room_number(reveal: &Reveal, seeds: &[String]) -> Result<u8, String> {
    if reveal.commitment.game != ROOM_GAME
        || reveal.client_seed != dealer_client_seed(ROOM_GAME, seeds)?
    {
        return Err("Roulette room contribution does not match the player seeds".into());
    }
    Ok(reveal.entropy()?.below(37) as u8)
}

/// The pocket of a round drawn under its signed roster, and when that roster
/// locked. Nothing the operator signs into the roster feeds the draw: it is
/// [`room_number`] of the listed seeds, which the roster must name exactly.
pub fn room_number_audited(
    reveal: &Reveal,
    roster: &SignedEvidence,
    expected_public_key: &str,
    seeds: &[String],
) -> Result<(u8, i64), String> {
    let claim = room_evidence::reveal_roster::<Room>(reveal, roster, expected_public_key, seeds)?;
    Ok((room_number(reveal, seeds)?, claim.locked_at_ms))
}

/// Friend-room rounds started at or after this instant (2026-12-16T00:00:00
/// +08:00, after the release of signed Roulette room evidence) always carry a
/// signed `audit`. It must not precede that release: rounds the earlier server
/// settled before it are unsigned. The constant exists so that a payout proof from such a round
/// cannot be downgraded to the earlier unsigned form by deleting `audit`,
/// while payout proofs issued before the release keep verifying.
pub const SIGNED_ROOMS_SINCE_MS: u64 = 1_797_350_400_000;

/// The start time of a round, read from its draw id (the id is bound into the
/// seed commitment). Only the spelling the server issues counts: a canonical
/// lowercase, hyphenated UUIDv7 with the RFC 4122 variant, whose first 48 bits
/// are Unix milliseconds. Any other id gives no time.
fn round_started_ms(draw_id: &str) -> Option<u64> {
    let id = draw_id.as_bytes();
    let canonical = id.len() == 36
        && id.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => matches!(c, b'0'..=b'9' | b'a'..=b'f'),
        })
        && id[14] == b'7'
        && matches!(id[19], b'8' | b'9' | b'a' | b'b');
    if !canonical {
        return None;
    }
    u64::from_str_radix(&format!("{}{}", &draw_id[..8], &draw_id[9..13]), 16).ok()
}

/// A payout proof without `audit` stands only for a round that provably
/// started before [`SIGNED_ROOMS_SINCE_MS`].
fn unsigned_payout_allowed(reveal: &Reveal) -> bool {
    round_started_ms(&reveal.commitment.draw_id).is_some_and(|at| at < SIGNED_ROOMS_SINCE_MS)
}

/// How long before a bettor saved their pre-bet receipt a genuine round may
/// have started. Betting lasts 10 s; the margin covers browser clock error.
pub const MAX_RECEIPT_AFTER_ROUND_START_MS: u64 = 10 * 60_000;

/// Checks the round time of a staked payout proof without `audit` against the
/// time the bettor's own browser recorded in its pre-bet receipt, so that an
/// operator-chosen, backdated draw id cannot pass for a round from before
/// [`SIGNED_ROOMS_SINCE_MS`]. Every receipt the client has saved for a room
/// carries `observed_at_ms`, so a receipt without it is refused.
pub fn check_unsigned_receipt_time(reveal: &Reveal, observed: u64) -> Result<(), String> {
    let started = round_started_ms(&reveal.commitment.draw_id)
        .filter(|at| *at < SIGNED_ROOMS_SINCE_MS)
        .ok_or("missing signed Roulette proof")?;
    if observed >= SIGNED_ROOMS_SINCE_MS {
        return Err(
            "missing signed Roulette proof: the receipt was saved after signed room evidence began"
                .into(),
        );
    }
    if started.saturating_add(MAX_RECEIPT_AFTER_ROUND_START_MS) < observed {
        return Err("Roulette round ID predates the saved receipt".into());
    }
    Ok(())
}

/// What an unsigned staked proof cannot show on its own.
pub const UNSIGNED_PAYOUT_SCOPE: &str = " An unsigned Roulette room payout proof is dated only by its operator-chosen round ID: without a saved pre-bet receipt, a backdated round ID cannot be detected.";

/// A room round proof with payout fields that carries no signed `audit`.
pub fn is_unsigned_payout(proof: &Value) -> bool {
    proof.get("audit").is_none_or(Value::is_null)
        && ["wagers", "stake", "payout", "delta"]
            .iter()
            .any(|key| proof.get(key).is_some())
}

pub fn verify_room(proof: &Value) -> Result<Value, String> {
    verify_room_with_key(proof, None)
}

/// With a pinned key the round must carry signed evidence under that key.
pub fn verify_room_with_key(proof: &Value, pinned_key: Option<&str>) -> Result<Value, String> {
    if let Some(verified) = room_evidence::verify_standalone::<Room>(proof, pinned_key) {
        return verified;
    }
    let reveal: Reveal =
        serde_json::from_value(proof["reveal"].clone()).map_err(|e| e.to_string())?;
    let seeds: Vec<String> =
        serde_json::from_value(proof["player_seeds"].clone()).map_err(|e| e.to_string())?;
    let number = match proof.get("audit").filter(|audit| !audit.is_null()) {
        Some(audit) => {
            let audit: Audit = serde_json::from_value(audit.clone()).map_err(|e| e.to_string())?;
            let key = pinned_key.unwrap_or(&audit.roster.public_key);
            if audit.beacon.is_some() {
                return Err("invalid Roulette roster".into());
            }
            let (number, locked_at_ms) = room_number_audited(&reveal, &audit.roster, key, &seeds)?;
            room_evidence::verify_settlement::<Room>(&audit, key, &reveal, number, locked_at_ms)?;
            let wagers: Option<Vec<Wager>> = proof
                .get("wagers")
                .map(|wagers| serde_json::from_value(wagers.clone()))
                .transpose()
                .map_err(|e| e.to_string())?;
            room_evidence::verify_bettor::<Room>(&audit, key, wagers.as_ref())?;
            number
        }
        None if pinned_key.is_some() => return Err("missing signed Roulette proof".into()),
        None if is_unsigned_payout(proof) && !unsigned_payout_allowed(&reveal) => {
            return Err("missing signed Roulette proof".into())
        }
        None => room_number(&reveal, &seeds)?,
    };
    if proof["number"] != number {
        return Err("Roulette pocket differs from the replayed draw".into());
    }
    if proof.get("wagers").is_none() {
        if ["stake", "payout", "delta"]
            .iter()
            .any(|key| proof.get(key).is_some())
        {
            return Err("Roulette payout proof is missing wagers".into());
        }
        return Ok(json!({"number":number}));
    }
    let wagers: Vec<Wager> =
        serde_json::from_value(proof["wagers"].clone()).map_err(|e| e.to_string())?;
    let stake = stake(&wagers).ok_or("Invalid roulette wagers")?;
    let payout = payout(&wagers, number);
    let delta = payout - stake;
    if proof["stake"] != stake || proof["payout"] != payout || proof["delta"] != delta {
        return Err("Roulette payout differs from the replayed wager".into());
    }
    Ok(json!({"number":number,"wagers":wagers,"stake":stake,"payout":payout,"delta":delta}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proof::commit;

    #[test]
    fn room_replays_one_pocket_and_each_players_payout() {
        let server_seed = "ab".repeat(32);
        let seeds = vec!["12".repeat(32), "34".repeat(32)];
        let reveal = Reveal {
            commitment: commit(
                ROOM_GAME,
                "019a0000-0000-7000-8000-000000000000",
                &server_seed,
            )
            .unwrap(),
            client_seed: dealer_client_seed(ROOM_GAME, &seeds).unwrap(),
            server_seed,
        };
        let number = room_number(&reveal, &seeds).unwrap();
        let public = json!({"kind":ROOM_GAME,"reveal":reveal,"player_seeds":seeds,"number":number});
        assert_eq!(verify_room(&public).unwrap(), json!({"number":number}));

        for (pocket, payout) in [(number, 180), ((number + 1) % 37, 0)] {
            let mut proof = public.clone();
            proof["wagers"] = json!([Wager {
                selection: Selection::Number { value: pocket },
                amount: 5,
            }]);
            proof["stake"] = json!(5);
            proof["payout"] = json!(payout);
            proof["delta"] = json!(payout - 5);
            let checked = verify_room(&proof).unwrap();
            assert_eq!(checked["number"], number);
            assert_eq!(checked["payout"], payout);
            proof["payout"] = json!(payout + 1);
            assert!(verify_room(&proof).is_err());
        }

        let mut tampered = public;
        tampered["player_seeds"][0] = json!("56".repeat(32));
        assert!(verify_room(&tampered).is_err());
    }
}
