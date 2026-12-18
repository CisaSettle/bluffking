//! Commit to a server seed, collect seated browsers' seeds and shuffle locally.
//! The full eight-deck shoe can be reconstructed only after retirement.
use super::{rules, ShoeTree};
use crate::beacon::{self, Beacon};
use crate::proof::{dealer_client_seed, seed_bytes, sha256_fields, Entropy};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const GAME: &str = "baccarat-shuffle";
const PROTOCOL: &str = "bluffking-baccarat-shuffle-v2";
pub const SHOE_LIFETIME_MS: i64 = 30 * 60_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub game: String,
    pub protocol: String,
    pub draw_id: String,
    pub seed_deadline_ms: i64,
    pub commitment: String,
}

impl Plan {
    pub fn new(id: String, deadline: i64, seed: &[u8; 32]) -> Self {
        let commitment = hex::encode(sha256_fields(&[
            PROTOCOL.as_bytes(),
            id.as_bytes(),
            &deadline.to_be_bytes(),
            seed,
        ]));
        Self {
            game: GAME.into(),
            protocol: PROTOCOL.into(),
            draw_id: id,
            seed_deadline_ms: deadline,
            commitment,
        }
    }
    pub fn expires_at_ms(&self) -> i64 {
        self.seed_deadline_ms.saturating_add(SHOE_LIFETIME_MS)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub kind: String,
    pub plan: Plan,
    pub player_seeds: Vec<String>,
    pub server_seed: String,
    pub shoe_root: String,
    pub card_count: usize,
}

pub fn derive(
    plan: &Plan,
    player_seeds: &[String],
    seed: &[u8; 32],
) -> Result<(Vec<u8>, [u8; 32]), String> {
    if plan.draw_id.is_empty()
        || plan.seed_deadline_ms <= 0
        || *plan != Plan::new(plan.draw_id.clone(), plan.seed_deadline_ms, seed)
    {
        return Err("Baccarat shuffle seed differs from the committed plan".into());
    }
    // A shoe must have at least one browser contribution. Duplicate and
    // noncanonical lists are rejected by the same fold used by Sic Bo.
    let players = seed_bytes(&dealer_client_seed(GAME, player_seeds)?)?;
    let derive =
        |domain: &[u8]| sha256_fields(&[domain, plan.commitment.as_bytes(), seed, &players]);
    Ok((
        shuffled(derive(b"bluffking-baccarat-shuffle-v2/order")),
        derive(b"bluffking-baccarat-shuffle-v2/salts"),
    ))
}

fn shuffled(order: [u8; 32]) -> Vec<u8> {
    let mut entropy = Entropy::new(order);
    let mut cards: Vec<u8> = (0..8).flat_map(|_| 0..52).collect();
    for i in (1..cards.len()).rev() {
        let j = entropy.below((i + 1) as u64) as usize;
        cards.swap(i, j);
    }
    rules::burn(&mut cards);
    cards
}

impl Proof {
    pub fn new(
        plan: Plan,
        player_seeds: Vec<String>,
        seed: &[u8; 32],
        root: [u8; 32],
        count: usize,
    ) -> Self {
        Self {
            kind: GAME.into(),
            plan,
            player_seeds,
            server_seed: hex::encode(seed),
            shoe_root: hex::encode(root),
            card_count: count,
        }
    }
}

/// A persisted round retains the exact commitment attached when its shoe was created.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum RecordedPlan {
    Local(Plan),
    Archived(ArchivedPlan),
}

impl RecordedPlan {
    pub fn expires_at_ms(&self) -> i64 {
        match self {
            Self::Local(p) => p.expires_at_ms(),
            Self::Archived(p) => p.beacon_at_ms.saturating_add(SHOE_LIFETIME_MS),
        }
    }
    pub(super) fn draw_id(&self) -> &str {
        match self {
            Self::Local(p) => &p.draw_id,
            Self::Archived(p) => &p.draw_id,
        }
    }
    pub(super) fn commitment(&self) -> &str {
        match self {
            Self::Local(p) => &p.commitment,
            Self::Archived(p) => &p.commitment,
        }
    }
}

pub fn verify(value: &Value) -> Result<Value, String> {
    if value["kind"] != GAME {
        return Err("invalid Baccarat shuffle proof".into());
    }
    let (cards, salts) = if value["plan"]["protocol"] == ARCHIVE_PROTOCOL {
        let proof: ArchivedProof =
            serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        let (order, salts) =
            archived_derivation(&proof.plan, &proof.beacon, &seed_bytes(&proof.server_seed)?)?;
        (shuffled(order), salts)
    } else {
        let proof: Proof = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        derive(
            &proof.plan,
            &proof.player_seeds,
            &seed_bytes(&proof.server_seed)?,
        )?
    };
    let id = value["plan"]["draw_id"]
        .as_str()
        .ok_or("Missing Baccarat shoe ID")?;
    let root = ShoeTree::new(id, &cards, &salts).root();
    if value["card_count"] != cards.len() || value["shoe_root"] != hex::encode(root) {
        return Err("Reconstructed Baccarat shoe differs from the committed shoe".into());
    }
    Ok(value.clone())
}

// Retired proofs carry the historical pulse signature. Replay uses the
// supplied signature offline and never selects or fetches a pulse.
const ARCHIVE_PROTOCOL: &str = "bluffking-baccarat-shuffle-v1";
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArchivedPlan {
    pub game: String,
    pub protocol: String,
    pub draw_id: String,
    pub beacon_round: u64,
    pub beacon_at_ms: i64,
    pub commitment: String,
}

impl ArchivedPlan {
    fn new(id: String, round: u64, seed: &[u8; 32]) -> Self {
        let commitment = hex::encode(sha256_fields(&[
            ARCHIVE_PROTOCOL.as_bytes(),
            id.as_bytes(),
            &round.to_be_bytes(),
            seed,
        ]));
        Self {
            game: GAME.into(),
            protocol: ARCHIVE_PROTOCOL.into(),
            draw_id: id,
            beacon_round: round,
            beacon_at_ms: beacon::round_time_ms(round),
            commitment,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchivedProof {
    pub kind: String,
    pub plan: ArchivedPlan,
    pub beacon: Beacon,
    pub server_seed: String,
    pub shoe_root: String,
    pub card_count: usize,
}

fn archived_derivation(
    plan: &ArchivedPlan,
    beacon: &Beacon,
    seed: &[u8; 32],
) -> Result<([u8; 32], [u8; 32]), String> {
    if plan.beacon_round != beacon.round
        || *plan != ArchivedPlan::new(plan.draw_id.clone(), beacon.round, seed)
    {
        return Err("Baccarat shuffle seed or beacon differs from the committed plan".into());
    }
    let randomness = beacon::verify(beacon)?;
    let order = sha256_fields(&[
        b"bluffking-baccarat-shuffle-v1/order",
        plan.draw_id.as_bytes(),
        seed,
        &randomness,
    ]);
    let salts = sha256_fields(&[
        b"bluffking-baccarat-shuffle-v1/salts",
        plan.draw_id.as_bytes(),
        seed,
        &randomness,
    ]);
    Ok((order, salts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baccarat::Commitment;
    use crate::document::verify_document;
    use serde_json::json;

    #[test]
    fn local_shuffle_binds_seed_list_and_pre_shuffle_receipt() {
        let seeds = vec![hex::encode([1; 32]), hex::encode([2; 32])];
        let seed = [43; 32];
        let plan = Plan::new("test-shoe".into(), 100, &seed);
        assert!(derive(&plan, &[], &seed).is_err());
        assert!(derive(&plan, &[seeds[1].clone(), seeds[0].clone()], &seed).is_err());
        let (cards, salts) = derive(&plan, &seeds, &seed).unwrap();
        assert!((405..=414).contains(&cards.len()));
        let tree = ShoeTree::new(&plan.draw_id, &cards, &salts);
        let proof = Proof::new(plan.clone(), seeds.clone(), &seed, tree.root(), cards.len());
        let mut remaining = cards.clone();
        let result = rules::deal(&mut remaining).unwrap();
        let round = Commitment::new(
            "round".into(),
            plan.draw_id.clone(),
            tree.root(),
            cards.len(),
            0,
        )
        .with_shuffle(RecordedPlan::Local(plan.clone()));
        let opened = tree.prove(round, &cards, &salts, cards.len() - remaining.len(), result);
        let receipt = json!({
            "protocol": "bluffking-receipt-v1",
            "observed_at_ms": plan.seed_deadline_ms - 1,
            "terms": {"kind": GAME, "round_id": plan.draw_id},
            "commitment": plan,
            "client_seed": seeds[1],
        });
        let mut document =
            json!({"proof": opened, "shoe_shuffle": proof, "shoe_shuffle_receipt": receipt});
        let result = verify_document(&document, None).unwrap();
        assert_eq!(result["result"]["shoe_shuffle_receipt_matched"], false);
        let result = verify_document(&document, Some(&receipt)).unwrap();
        assert_eq!(result["result"]["shoe_shuffle_receipt_matched"], true);
        let mut wrong_receipt = receipt.clone();
        wrong_receipt["client_seed"] = json!(hex::encode([3; 32]));
        assert!(verify_document(&document, Some(&wrong_receipt)).is_err());
        let mut altered = document.clone();
        altered["shoe_shuffle"]["player_seeds"][0] = json!(hex::encode([0; 32]));
        assert!(verify_document(&altered, None).is_err());
        document["shoe_shuffle_receipt"]["observed_at_ms"] = json!(plan.seed_deadline_ms);
        assert!(verify_document(&document, None).is_err());
        document
            .as_object_mut()
            .unwrap()
            .remove("shoe_shuffle_receipt");
        assert_eq!(
            verify_document(&document, None).unwrap()["result"]["shoe_shuffle_receipt_matched"],
            false
        );
        document["shoe_shuffle"]["server_seed"] = json!(hex::encode([42; 32]));
        assert!(verify_document(&document, None).is_err());
    }

    #[test]
    fn archived_shoe_replays_offline() {
        let pulse = Beacon {
            round: 2,
            signature: "b6b6a585449b66eb12e875b64fcbab3799861a00e4dbf092d99e969a5eac57dd3f798acf61e705fe4f093db926626807".into(),
        };
        let seed = [43; 32];
        let plan = ArchivedPlan::new("archived".into(), pulse.round, &seed);
        let (order, salts) = archived_derivation(&plan, &pulse, &seed).unwrap();
        let cards = shuffled(order);
        let root = ShoeTree::new(&plan.draw_id, &cards, &salts).root();
        let proof = json!({ "kind": GAME, "plan": plan, "beacon": pulse, "server_seed": hex::encode(seed), "shoe_root": hex::encode(root), "card_count": cards.len() });
        assert_eq!(verify(&proof).unwrap(), proof);
    }
}
