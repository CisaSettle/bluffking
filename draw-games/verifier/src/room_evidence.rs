//! The signed evidence chain of one dealer-room round, shared by its games.
//!
//! The operator signs each accepted wager revision (an [`Acceptance`]), the
//! [`Roster`] locked when betting closes, and one [`Terminal`]: the settlement
//! or a void. The roster lists salted hashes of the active acceptances and the
//! bettors' seeds, so a player can check their own wager without the shared
//! proof publishing anyone's stake or account. A [`Game`] names the kinds and
//! the wager and outcome types.
use crate::beacon::Beacon;
use crate::evidence::SignedEvidence;
use crate::proof::{self, seed_bytes, sha256_fields, Reveal};
use serde::de::{DeserializeOwned, Error as _};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Room seats (humans and AI) bound how many player seeds a round can list.
const MAX_ROOM_SEEDS: usize = 8;
const VOID_REASONS: [&str; 3] = ["server_restart", "room_closed", "invalid_draw"];

/// The kind strings of one game's evidence.
pub struct Kinds {
    /// Used in verifier messages.
    pub name: &'static str,
    /// The committed game, and the kind of a settled round proof.
    pub room: &'static str,
    pub acceptance: &'static str,
    pub recovery: &'static str,
    pub roster: &'static str,
    pub void: &'static str,
    pub settlement: &'static str,
    /// Domain label of [`evidence_hash`].
    pub hash_domain: &'static [u8],
}

/// A settled outcome and the terminal field that carries it.
pub trait Outcome: Copy + PartialEq + Serialize + DeserializeOwned + Send + Sync + 'static {
    const FIELD: &'static str;
}
impl Outcome for [u8; 3] {
    const FIELD: &'static str = "dice";
}
impl Outcome for u8 {
    const FIELD: &'static str = "number";
}

pub trait Game {
    const KINDS: Kinds;
    type Wager: Clone + PartialEq + Serialize + DeserializeOwned + Send + Sync + 'static;
    type Outcome: Outcome;
    fn valid_wager(wager: &Self::Wager) -> bool;
    /// Whether a roster may name `beacon_round` (pulse-scheduled rounds only).
    fn scheduled(_locked_at_ms: i64, _beacon_round: u64) -> Result<bool, String> {
        Ok(false)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WalletUnit {
    Beans,
    Practice,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    bound(serialize = "W: Serialize", deserialize = "W: DeserializeOwned")
)]
pub struct Acceptance<W> {
    pub kind: String,
    pub round_id: String,
    pub commitment: String,
    pub accepted_at_ms: i64,
    pub revision: u64,
    pub unit: WalletUnit,
    /// A per-revision salt conceals the wager and revision in the public hash.
    pub nonce: String,
    pub wager: Option<W>,
    pub client_seed: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    pub kind: String,
    pub round_id: String,
    pub commitment: String,
    pub locked_at_ms: i64,
    /// Only Sic Bo rosters of the pulse-scheduled rounds (2026-11-28 to 12-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beacon_round: Option<u64>,
    pub active_receipts: Vec<String>,
    pub player_seeds: Vec<String>,
}

/// A settlement (`outcome`, no `reason`) or a void (`reason`, no `outcome`).
/// The outcome is signed under its game's field name ([`Outcome::FIELD`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal<O> {
    pub kind: String,
    pub round_id: String,
    pub commitment: String,
    pub recorded_at_ms: i64,
    pub reason: Option<String>,
    pub roster_hash: Option<String>,
    pub outcome: Option<O>,
}

impl<O: Outcome> Serialize for Terminal<O> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut claim = serializer.serialize_struct("Terminal", 7)?;
        claim.serialize_field("kind", &self.kind)?;
        claim.serialize_field("round_id", &self.round_id)?;
        claim.serialize_field("commitment", &self.commitment)?;
        claim.serialize_field("recorded_at_ms", &self.recorded_at_ms)?;
        claim.serialize_field("reason", &self.reason)?;
        claim.serialize_field("roster_hash", &self.roster_hash)?;
        claim.serialize_field(O::FIELD, &self.outcome)?;
        claim.end()
    }
}

impl<'de, O: Outcome> Deserialize<'de> for Terminal<O> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        fn field<T: DeserializeOwned, E: serde::de::Error>(
            fields: &mut Map<String, Value>,
            name: &'static str,
            required: bool,
        ) -> Result<T, E> {
            if required && !fields.contains_key(name) {
                return Err(E::missing_field(name));
            }
            serde_json::from_value(fields.remove(name).unwrap_or(Value::Null)).map_err(E::custom)
        }
        let mut fields = Map::deserialize(deserializer)?;
        let claim = Self {
            kind: field(&mut fields, "kind", true)?,
            round_id: field(&mut fields, "round_id", true)?,
            commitment: field(&mut fields, "commitment", true)?,
            recorded_at_ms: field(&mut fields, "recorded_at_ms", true)?,
            reason: field(&mut fields, "reason", false)?,
            roster_hash: field(&mut fields, "roster_hash", false)?,
            outcome: field(&mut fields, O::FIELD, false)?,
        };
        match fields.keys().next() {
            Some(unknown) => Err(D::Error::custom(format!("unknown field `{unknown}`"))),
            None => Ok(claim),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    pub roster: SignedEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beacon: Option<Beacon>,
    pub terminal: SignedEvidence,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<SignedEvidence>,
}

fn signed(value: &Value) -> Result<SignedEvidence, String> {
    serde_json::from_value(value.clone()).map_err(|error| error.to_string())
}

pub fn evidence_hash<G: Game>(evidence: &SignedEvidence) -> String {
    hex::encode(sha256_fields(&[
        G::KINDS.hash_domain,
        evidence.public_key.as_bytes(),
        evidence.payload.as_bytes(),
        evidence.signature.as_bytes(),
    ]))
}

pub fn verify_roster<G: Game>(evidence: &SignedEvidence, key: &str) -> Result<Roster, String> {
    let claim: Roster = evidence.verify(key)?;
    let _ = proof::dealer_client_seed(G::KINDS.room, &claim.player_seeds)?;
    let scheduled = match claim.beacon_round {
        Some(round) => G::scheduled(claim.locked_at_ms, round)?,
        None => true,
    };
    if claim.kind != G::KINDS.roster
        || !scheduled
        || claim.active_receipts.len() > MAX_ROOM_SEEDS
        || claim.active_receipts.len() < claim.player_seeds.len()
        || !claim
            .active_receipts
            .windows(2)
            .all(|pair| pair[0] < pair[1])
        || claim
            .active_receipts
            .iter()
            .any(|hash| seed_bytes(hash).is_err())
    {
        return Err(format!("invalid {} roster", G::KINDS.name));
    }
    Ok(claim)
}

/// The roster a reveal was drawn under: the same round, commitment and seeds.
pub fn reveal_roster<G: Game>(
    reveal: &Reveal,
    roster: &SignedEvidence,
    key: &str,
    player_seeds: &[String],
) -> Result<Roster, String> {
    let claim = verify_roster::<G>(roster, key)?;
    if reveal.commitment.game != G::KINDS.room
        || claim.round_id != reveal.commitment.draw_id
        || claim.commitment != reveal.commitment.commitment
        || claim.player_seeds != player_seeds
    {
        return Err(format!(
            "{} reveal does not match its signed roster",
            G::KINDS.name
        ));
    }
    Ok(claim)
}

pub fn verify_acceptance<G: Game>(
    evidence: &SignedEvidence,
    key: &str,
) -> Result<Acceptance<G::Wager>, String> {
    let claim: Acceptance<G::Wager> = evidence.verify(key)?;
    let valid_wager = match (&claim.wager, &claim.client_seed) {
        (Some(wager), Some(seed)) => G::valid_wager(wager) && seed_bytes(seed).is_ok(),
        (None, None) => true,
        _ => false,
    };
    if claim.kind != G::KINDS.acceptance
        || claim.revision == 0
        || seed_bytes(&claim.nonce).is_err()
        || seed_bytes(&claim.commitment).is_err()
        || !valid_wager
    {
        return Err(format!("invalid {} wager acceptance", G::KINDS.name));
    }
    Ok(claim)
}

pub fn acceptance_in_roster<G: Game>(
    evidence: &SignedEvidence,
    claim: &Acceptance<G::Wager>,
    roster: &Roster,
) -> Result<bool, String> {
    let name = G::KINDS.name;
    if claim.round_id != roster.round_id || claim.commitment != roster.commitment {
        return Err(format!("{name} roster differs from the signed acceptance"));
    }
    if !roster
        .active_receipts
        .contains(&evidence_hash::<G>(evidence))
    {
        return Ok(false);
    }
    if claim.accepted_at_ms > roster.locked_at_ms
        || !claim
            .client_seed
            .as_ref()
            .is_some_and(|seed| roster.player_seeds.contains(seed))
    {
        return Err(format!("Invalid active {name} wager in the signed roster"));
    }
    Ok(true)
}

/// The signed settlement of a round drawn at `drawn_at_ms` under `audit.roster`.
pub fn verify_settlement<G: Game>(
    audit: &Audit,
    key: &str,
    reveal: &Reveal,
    outcome: G::Outcome,
    drawn_at_ms: i64,
) -> Result<(), String> {
    let terminal: Terminal<G::Outcome> = audit.terminal.verify(key)?;
    if terminal.kind != G::KINDS.settlement
        || terminal.round_id != reveal.commitment.draw_id
        || terminal.commitment != reveal.commitment.commitment
        || terminal.recorded_at_ms < drawn_at_ms
        || terminal.reason.is_some()
        || terminal.roster_hash.as_deref() != Some(&evidence_hash::<G>(&audit.roster))
        || terminal.outcome != Some(outcome)
    {
        return Err(format!(
            "{} settlement does not match the reveal",
            G::KINDS.name
        ));
    }
    Ok(())
}

/// A payout proof asserts `wager`: its signed acceptance must be active in the
/// roster and name the same wager. A room-wide proof carries neither.
pub fn verify_bettor<G: Game>(
    audit: &Audit,
    key: &str,
    wager: Option<&G::Wager>,
) -> Result<Option<Acceptance<G::Wager>>, String> {
    let name = G::KINDS.name;
    let Some(acceptance) = &audit.acceptance else {
        return match wager {
            Some(_) => Err(format!("missing {name} wager acceptance")),
            None => Ok(None),
        };
    };
    let roster: Roster = audit.roster.verify(key)?;
    let claim = verify_acceptance::<G>(acceptance, key)?;
    if !acceptance_in_roster::<G>(acceptance, &claim, &roster)? || claim.wager.as_ref() != wager {
        return Err(format!(
            "{name} wager acceptance is not in the signed roster"
        ));
    }
    Ok(Some(claim))
}

/// Verifies a void independently of the room or a settlement history row.
pub fn verify_void<G: Game>(value: &Value, key: &str) -> Result<Value, String> {
    let name = G::KINDS.name;
    let terminal: Terminal<G::Outcome> = signed(&value["terminal"])?.verify(key)?;
    if terminal.kind != G::KINDS.void
        || terminal.outcome.is_some()
        || !terminal
            .reason
            .as_deref()
            .is_some_and(|reason| VOID_REASONS.contains(&reason))
        || value["round_id"].as_str() != Some(&terminal.round_id)
        || seed_bytes(&terminal.commitment).is_err()
    {
        return Err(format!("invalid {name} void"));
    }
    if let Some(roster) = value.get("roster").filter(|v| !v.is_null()) {
        let roster = signed(roster)?;
        let claim = verify_roster::<G>(&roster, key)?;
        if claim.round_id != terminal.round_id
            || claim.commitment != terminal.commitment
            || terminal.recorded_at_ms < claim.locked_at_ms
            || terminal.roster_hash.as_deref() != Some(&evidence_hash::<G>(&roster))
        {
            return Err(format!("{name} void does not match its roster"));
        }
    } else if terminal.roster_hash.is_some() {
        return Err(format!("missing {name} void roster"));
    }
    Ok(value.clone())
}

/// A roster, acceptance or void exported on its own; `None` for a round proof.
pub fn verify_standalone<G: Game>(
    value: &Value,
    pinned_key: Option<&str>,
) -> Option<Result<Value, String>> {
    let kind = value["kind"].as_str()?;
    let claim = |claim: Result<Value, serde_json::Error>| claim.map_err(|error| error.to_string());
    Some(if kind == G::KINDS.roster {
        signed(&value["roster"]).and_then(|evidence| {
            let key = pinned_key.unwrap_or(&evidence.public_key);
            claim(serde_json::to_value(verify_roster::<G>(&evidence, key)?))
        })
    } else if kind == G::KINDS.acceptance {
        signed(&value["acceptance"]).and_then(|evidence| {
            let key = pinned_key.unwrap_or(&evidence.public_key);
            claim(serde_json::to_value(verify_acceptance::<G>(
                &evidence, key,
            )?))
        })
    } else if kind == G::KINDS.void {
        pinned_key
            .or_else(|| value["terminal"]["public_key"].as_str())
            .ok_or_else(|| format!("missing {} evidence key", G::KINDS.name))
            .and_then(|key| verify_void::<G>(value, key))
    } else {
        return None;
    })
}
