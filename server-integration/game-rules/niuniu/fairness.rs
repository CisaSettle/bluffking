//! Niuniu uses Hold'em's pf2 shuffle + DLEQ proofs. Deal positions are five
//! consecutive cards per ascending seat, NOT Hold'em's two rounds and board.
//! Default dealing uses the shared player commit/reveal exchange.
//! Only completed hands can be opened, never the master.
//! 纯数字 rooms (`niuniu-number-v2`) deal the same 52-card final deck in order,
//! skipping 10/J/Q/K; the proof opens every position up to the last dealt
//! card, so the skipped cards are shown to be 10s and face cards. Hands
//! already stored as `niuniu-number-v1` skipped only J/Q/K and still prove so.

use super::rules::Card;
use mental_poker::pf2;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

pub const LAYOUT: &str = "niuniu-five-v1";
pub const NUMBER_LAYOUT: &str = "niuniu-number-v2";
/// Stored 纯数字 hands from before 10 left the deck: only J/Q/K were skipped.
pub const NUMBER_V1_LAYOUT: &str = "niuniu-number-v1";

/// Checkpoint and private database column only. Never serialize into a view.
#[derive(Clone, Serialize, Deserialize)]
pub struct Secret {
    pub hand_id: Uuid,
    master: [u8; 32],
    commit: String,
    seats: Vec<u8>,
    exchange: crate::zjh::fairness::Stored,
    /// 纯数字: J/Q/K positions are skipped when dealing.
    #[serde(default)]
    number_only: bool,
    /// 纯数字 also skips 10s. Absent only on stored `niuniu-number-v1` hands.
    #[serde(default)]
    no_ten: bool,
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NiuniuProofSecret")
            .field("hand_id", &self.hand_id)
            .finish_non_exhaustive()
    }
}
impl Secret {
    pub(super) fn exchange_view(&self) -> Value {
        self.exchange.public()
    }

    pub fn layout(&self) -> &'static str {
        match (self.number_only, self.no_ten) {
            (false, _) => LAYOUT,
            (true, true) => NUMBER_LAYOUT,
            (true, false) => NUMBER_V1_LAYOUT,
        }
    }

    pub fn commitment(&self) -> Value {
        json!({"scheme": pf2::SCHEME, "layout": self.layout(), "hand_id": self.hand_id,
            "commit": self.commit, "dealt_seats": self.seats, "entropy": "players", "exchange": self.exchange.public()})
    }
}

pub(crate) fn card(id: u8) -> Card {
    // pf2: 2..A, spades/hearts/diamonds/clubs; Niuniu: A..K, spades/hearts/clubs/diamonds.
    Card {
        rank: if id / 4 == 12 { 1 } else { id / 4 + 2 },
        suit: [0, 1, 3, 2][(id % 4) as usize],
    }
}

/// pf2 ids 32..47 are 10, J, Q and K; 36..47 alone are J, Q and K.
fn skipped(id: u8, no_ten: bool) -> bool {
    (if no_ten { 32 } else { 36 }..48).contains(&id)
}

/// Final-deck positions that are dealt, in deal order: all of them, or with
/// 纯数字 only A–9 (A–10 on stored `niuniu-number-v1` hands).
fn dealt_positions(ids: &[u8], number_only: bool, no_ten: bool) -> Vec<usize> {
    (0..ids.len())
        .filter(|p| !(number_only && skipped(ids[*p], no_ten)))
        .collect()
}

pub fn deal(
    pending: &crate::zjh::fairness::Pending,
    number_only: bool,
) -> Result<(Secret, Vec<Card>), &'static str> {
    if pending.phase != crate::zjh::fairness::Phase::Ready {
        return Err("entropy_not_ready");
    }
    let stored = &pending.stored;
    let rebuilt;
    let locked = match pending.locked_deck(pf2::SCHEME) {
        Some(locked) => locked,
        None => {
            rebuilt = pf2::LockedDeck::new(&stored.master, stored.hand_id);
            &rebuilt
        }
    };
    if hex::encode(locked.commit()) != stored.commitment {
        return Err("commit_mismatch");
    }
    let ids = locked.final_card_ids(&stored.inputs.client_seeds);
    let deck = dealt_positions(&ids, number_only, true)
        .into_iter()
        .map(|p| card(ids[p]))
        .collect();
    Ok((
        Secret {
            hand_id: stored.hand_id,
            master: stored.master,
            commit: stored.commitment.clone(),
            seats: stored.dealt_seats.clone(),
            exchange: stored.clone(),
            number_only,
            no_ten: true,
        },
        deck,
    ))
}

pub(super) fn build_proof(
    id: Uuid,
    secret: Secret,
    players: Value,
) -> Result<pf2::Bundle, &'static str> {
    if secret.hand_id != id
        || !(2..=6).contains(&secret.seats.len())
        || secret.seats.iter().any(|s| *s >= 6)
        || secret.seats.windows(2).any(|w| w[0] >= w[1])
    {
        return Err("invalid_proof_roster");
    }
    let locked = pf2::LockedDeck::new(&secret.master, id);
    if hex::encode(locked.commit()) != secret.commit {
        return Err("commit_mismatch");
    }
    let seeds = &secret.exchange.inputs.client_seeds;
    let ids = locked.final_card_ids(seeds);
    let dealt = dealt_positions(&ids, secret.number_only, secret.no_ten);
    let dealt = dealt
        .get(..secret.seats.len() * 5)
        .ok_or("invalid_proof_roster")?;
    let players = players.as_array().ok_or("invalid_players")?;
    if players.len() != secret.seats.len() {
        return Err("roster_mismatch");
    }
    let mut seen = std::collections::BTreeSet::new();
    for p in players {
        let seat = p["seat"].as_u64().ok_or("invalid_seat")?;
        let pos = secret
            .seats
            .iter()
            .position(|s| u64::from(*s) == seat)
            .ok_or("roster_mismatch")?;
        if !seen.insert(seat) {
            return Err("roster_mismatch");
        }
        let actual = p["cards"].as_array().ok_or("missing_cards")?;
        let expected: Vec<String> = dealt[pos * 5..pos * 5 + 5]
            .iter()
            .map(|p| card(ids[*p]).code())
            .collect();
        if actual.len() != 5
            || actual
                .iter()
                .zip(expected)
                .any(|(a, b)| a.as_str() != Some(b.as_str()))
        {
            return Err("card_mismatch");
        }
    }
    // All participants show at Niuniu completion. Undealt positions never open,
    // except 纯数字's skipped 10/J/Q/K before the last dealt card.
    let positions: Vec<usize> = (0..=dealt[dealt.len() - 1]).collect();
    locked
        .bundle(
            seeds,
            &secret.seats,
            &secret.exchange.withheld(),
            &positions,
            &mut rand::rngs::OsRng,
        )
        .map_err(|_| "proof_failed")
}
