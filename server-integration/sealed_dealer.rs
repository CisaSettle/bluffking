//! Process-isolated sealed dealer for ordinary all-human Hold'em tables.
//!
//! The game server receives only an opaque hand id, a deck commitment and
//! per-seat bearer tickets when a hand is created. Hole cards travel directly
//! from this worker to the owning browser over the worker's WebSocket endpoint;
//! they never cross the game-server process. Public board cards and contested
//! showdown cards are released only when the authoritative game loop reaches
//! those stages. The full deck can be released after settlement for owner-only
//! history/coach persistence.
//!
//! This is intentionally a single trusted dealer, not Mental Poker: players do
//! not shuffle, exchange key shares or participate in threshold decryption.

mod authorization;
#[cfg(test)]
mod privacy_tests;
pub use authorization::worker_verifying_key;

use crate::auth::constant_time::constant_time_eq;
use crate::sealed_wire;
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use futures::SinkExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, Semaphore};
use uuid::Uuid;

const INTERNAL_TOKEN_HEADER: &str = "x-sealed-dealer-token";
const DEALER_REQUEST_ATTEMPTS: usize = 3;
/// Each human can hold a dealer socket across hands. Include the same return
/// reserve as the room listener. Keep headroom for direct ticket requests and
/// sockets awaiting their first ticket on small installations.
fn hole_connection_limit(cfg: &crate::admission::AdmissionConfig) -> usize {
    (cfg.max_ws_connections + cfg.ws_returning_reserve).max(16_384)
}

/// A new socket must present its first ticket within this.
const HOLE_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// A socket with no VALID ticket for this long closes; the client reopens it
/// on the next hand. Long enough to span a typical wait between hands: a fresh
/// cross-border handshake is the fragile step (prod 2026-10-14), not an
/// established socket.
const HOLE_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// Keeps NAT/proxy state of an idle socket alive. Never extends the deadline.
const HOLE_KEEPALIVE: Duration = Duration::from_secs(30);
/// Unknown tickets tolerated per socket before it is closed.
const HOLE_MAX_MISSES: u8 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeatTicket {
    pub seat: u8,
    pub ticket: String,
}

/// Phase one of a verifiable deal (ADR-064 v2 on the sealed dealer): the
/// worker draws a master seed, locks its encrypted shuffled deck
/// (`pf2::LockedDeck`) and publishes only the deck commitment before any player
/// entropy exists, so it cannot pick a deck after seeing the client seeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitHandRequest {
    pub hand_id: Uuid,
    pub variant: engine::PokerVariant,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitHandResponse {
    pub seed_commit: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateHandRequest {
    pub hand_id: Uuid,
    pub variant: engine::PokerVariant,
    pub seats: Vec<u8>,
    #[serde(default)]
    pub bot_seats: Vec<u8>,
    /// Fresh per-hand player seeds collected after the commit, by seat. The
    /// deck is the locked deck in the public order those seeds select:
    /// `LockedDeck::new(master, hand_id).final_card_ids(client_seeds)`.
    #[serde(default)]
    pub client_seeds: BTreeMap<u8, [u8; 32]>,
    /// The commitment the game server obtained for this hand. The worker must
    /// still hold that exact pending commit: a worker restarted between commit
    /// and deal has lost it and refuses the deal (`hand_not_committed`). Every
    /// deal is committed; a request without this field is rejected.
    pub seed_commit: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateHandResponse {
    pub commitment: String,
    pub deck_seed_tag: [u8; 32],
    pub tickets: Vec<SeatTicket>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CompletedHandRequest {
    commitment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealBoardRequest {
    pub street: engine::Street,
}

/// Second run of an all-in runout dealt twice: the street the runs diverge
/// at. The worker returns that run's own cards from the deck positions right
/// after the first board.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealSecondRunRequest {
    pub from: engine::Street,
}

/// Deck positions of a second run that diverges at `from`, for a hand dealt
/// to `n` seats: directly after the first board (`2n+5..`).
pub fn second_run_positions(n: usize, from: engine::Street) -> std::ops::Range<usize> {
    let count = match from {
        engine::Street::Preflop => 0,
        engine::Street::Flop => 5,
        engine::Street::Turn => 2,
        engine::Street::River => 1,
    };
    (2 * n + 5)..(2 * n + 5 + count)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealCardsResponse {
    pub cards: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealShowdownRequest {
    pub seats: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealedSeat {
    pub seat: u8,
    pub cards: [u8; 2],
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevealShowdownResponse {
    pub seats: Vec<RevealedSeat>,
}

#[derive(Deserialize, Serialize)]
struct InsuranceSeatsRequest {
    seats: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
struct InsurancePotRequest {
    contenders: Vec<u8>,
    eligible: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
pub struct InsuranceOuts {
    pub seat: u8,
    pub outs: Vec<u8>,
    pub has_chop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinalDeckResponse {
    pub cards: Vec<u8>,
    pub seed: [u8; 32],
    pub nonce: [u8; 32],
    /// Committed master seed, released to the game server only at settlement
    /// (worker-internal; never sent to a client).
    pub server_seed: [u8; 32],
    #[serde(default)]
    pub client_seeds: BTreeMap<u8, [u8; 32]>,
}

fn final_deck(hand: &SealedHand) -> FinalDeckResponse {
    FinalDeckResponse {
        cards: hand.deck.clone(),
        seed: hand.seed,
        nonce: hand.nonce,
        server_seed: hand.server_seed,
        client_seeds: hand.client_seeds.clone(),
    }
}

/// Settlement guard: every card the engine settled with (board and showdown
/// holes) must sit at its position in the final deck. `seats` is the sorted
/// deal order. A worker that returned different cards during play than the
/// deck it settles with fails here, before the result is accepted.
pub fn check_settled_cards(
    seats: &[u8],
    deck: &[u8],
    result: &engine::game::HandResult,
    seat_of: impl Fn(engine::PlayerId) -> Option<u8>,
) -> Result<(), String> {
    let n = seats.len();
    let id = mental_poker::card_id::card_to_id;
    for (i, card) in result.board.all_cards().into_iter().enumerate() {
        if deck.get(2 * n + i) != Some(&id(card)) {
            return Err("settled board does not match the sealed deck".into());
        }
    }
    if let Some(run) = &result.run_twice {
        let range = second_run_positions(n, run.from_street);
        let shared = 5 - range.len();
        let board = run.second_board.all_cards();
        let first = result.board.all_cards();
        if board.len() != 5 || first.len() != 5 || board[..shared] != first[..shared] {
            return Err("settled second run does not share the first board".into());
        }
        for (offset, card) in board[shared..].iter().enumerate() {
            if deck.get(range.start + offset) != Some(&id(*card)) {
                return Err("settled second run does not match the sealed deck".into());
            }
        }
    }
    for entry in &result.showdown {
        let p = seat_of(entry.player_id)
            .and_then(|seat| seats.iter().position(|s| *s == seat))
            .ok_or("showdown seat was not dealt")?;
        let mut want = [deck[p], deck[n + p]];
        let mut got = entry.hole_cards.as_array().map(id);
        want.sort_unstable();
        got.sort_unstable();
        if want != got {
            return Err("settled showdown cards do not match the sealed deck".into());
        }
    }
    Ok(())
}

/// The verified secrets of a committed (v2) hand. Rebuilds the locked deck from
/// the released master seed and checks the commit, the final order and the
/// engine seed before anything is revealed or persisted. Rebuilding the locked
/// deck costs milliseconds of CPU, so it runs on the blocking pool.
pub async fn verified_reveal(
    hand_id: Uuid,
    variant: engine::PokerVariant,
    seed_commit: [u8; 32],
    deck: &FinalDeckResponse,
) -> Result<crate::pf_dealing::PfSecrets, String> {
    let master = deck.server_seed;
    let client_seeds = deck.client_seeds.clone();
    let cards = deck.cards.clone();
    let seed = deck.seed;
    tokio::task::spawn_blocking(move || {
        use mental_poker::pf2;
        let locked = pf2::LockedDeck::for_variant(&master, hand_id, variant);
        if locked.commit() != seed_commit {
            return Err("sealed master seed does not match its commit".to_string());
        }
        let engine_seed = pf2::engine_seed(&master, &client_seeds, hand_id);
        if engine_seed != seed || locked.final_card_ids(&client_seeds) != cards {
            return Err("sealed deck does not follow from the committed deck and seeds".into());
        }
        Ok(crate::pf_dealing::PfSecrets {
            hand_id,
            variant,
            server_seed: master,
            seed_commit,
            client_seeds,
            deck_seed: engine_seed,
            final_deck: cards,
            dealt_seats: Vec::new(),
            withheld_seats: Vec::new(),
        })
    })
    .await
    .map_err(|error| format!("sealed reveal check failed: {error}"))?
}

pub fn validate_final_deck(
    hand_id: Uuid,
    variant: engine::PokerVariant,
    commitment: &str,
    deck: &FinalDeckResponse,
) -> Result<(), String> {
    let size = mental_poker::card_id::deck_size(variant);
    if deck.cards.len() != size
        || deck
            .cards
            .iter()
            .any(|&card| !mental_poker::card_id::contains(variant, card))
        || deck
            .cards
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != size
    {
        return Err("sealed recovery deck is invalid".to_string());
    }
    let mut actual = Sha256::new();
    actual.update(b"bluffking:sealed-deck:v1");
    actual.update(hand_id.as_bytes());
    actual.update(deck.seed);
    actual.update(deck.nonce);
    actual.update(&deck.cards);
    if hex::encode(actual.finalize()) != commitment {
        return Err("sealed recovery commitment mismatch".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HoleDelivery {
    pub hand_id: Uuid,
    pub seat: u8,
    pub cards: [u8; 2],
    pub commitment: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DealerStage {
    Preflop,
    Flop,
    Turn,
    River,
    Showdown,
    Settled,
}

#[derive(Debug)]
struct SealedHand {
    variant: engine::PokerVariant,
    seats: Vec<u8>,
    deck: Vec<u8>,
    seed: [u8; 32],
    nonce: [u8; 32],
    /// Master seed of the hand's locked deck.
    server_seed: [u8; 32],
    /// That locked deck's published commit.
    seed_commit: [u8; 32],
    client_seeds: BTreeMap<u8, [u8; 32]>,
    commitment: String,
    tickets: HashMap<String, u8>,
    bot_seats: Vec<u8>,
    delivered_seats: std::collections::HashSet<u8>,
    stage: DealerStage,
    showdown_seats: Option<Vec<u8>>,
    /// The street a run-twice runout diverged at, once revealed. Fixed after
    /// the first reveal so a retry returns the same cards.
    second_run_from: Option<engine::Street>,
    /// Last create or mutating call, for [`HAND_IDLE_TTL`].
    touched: std::time::Instant,
}

impl SealedHand {
    fn create_response(&self) -> CreateHandResponse {
        let mut tickets: Vec<_> = self
            .tickets
            .iter()
            .map(|(ticket, &seat)| SeatTicket {
                seat,
                ticket: ticket.clone(),
            })
            .collect();
        tickets.sort_unstable_by_key(|ticket| ticket.seat);
        CreateHandResponse {
            commitment: self.commitment.clone(),
            deck_seed_tag: Sha256::digest(self.commitment.as_bytes()).into(),
            tickets,
        }
    }

    /// A committed (v2) deal: the locked deck in the order the player seeds
    /// select. `seed` is the secret engine seed, not a deck seed.
    fn new_committed(
        hand_id: Uuid,
        seats: Vec<u8>,
        pending: PendingCommit,
        client_seeds: BTreeMap<u8, [u8; 32]>,
    ) -> Result<(Self, Vec<SeatTicket>), &'static str> {
        let variant = pending.locked.variant();
        let deck = pending.locked.final_card_ids(&client_seeds);
        let seed = mental_poker::pf2::engine_seed(&pending.master, &client_seeds, hand_id);
        let server_seed = pending.master;
        let seed_commit = pending.locked.commit();
        let mut seats = seats;
        seats.sort_unstable();
        seats.dedup();
        if seats.len() < 2 || seats.len() > 9 {
            return Err("sealed dealer requires 2..=9 distinct seats");
        }
        if deck.len() < 2 * seats.len() + 10 {
            return Err("sealed deck cannot cover all dealt seats and both runouts");
        }
        let mut nonce = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let mut commit = Sha256::new();
        commit.update(b"bluffking:sealed-deck:v1");
        commit.update(hand_id.as_bytes());
        commit.update(seed);
        commit.update(nonce);
        commit.update(&deck);
        let commitment = hex::encode(commit.finalize());

        let mut tickets = HashMap::with_capacity(seats.len());
        let mut response_tickets = Vec::with_capacity(seats.len());
        for &seat in &seats {
            let mut raw = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut raw);
            let ticket = URL_SAFE_NO_PAD.encode(raw);
            tickets.insert(ticket.clone(), seat);
            response_tickets.push(SeatTicket { seat, ticket });
        }

        Ok((
            Self {
                variant,
                seats,
                deck,
                seed,
                nonce,
                server_seed,
                seed_commit,
                client_seeds,
                commitment,
                tickets,
                bot_seats: Vec::new(),
                delivered_seats: Default::default(),
                stage: DealerStage::Preflop,
                showdown_seats: None,
                second_run_from: None,
                touched: std::time::Instant::now(),
            },
            response_tickets,
        ))
    }

    fn hole_cards(&self, seat: u8) -> Option<[u8; 2]> {
        let n = self.seats.len();
        let index = self.seats.iter().position(|candidate| *candidate == seat)?;
        Some([*self.deck.get(index)?, *self.deck.get(index + n)?])
    }

    fn reveal_board(&mut self, street: engine::Street) -> Result<Vec<u8>, &'static str> {
        let n = self.seats.len();
        let (want, range) = match street {
            engine::Street::Flop => (DealerStage::Flop, (2 * n)..(2 * n + 3)),
            engine::Street::Turn if self.stage >= DealerStage::Flop => {
                (DealerStage::Turn, (2 * n + 3)..(2 * n + 4))
            }
            engine::Street::River if self.stage >= DealerStage::Turn => {
                (DealerStage::River, (2 * n + 4)..(2 * n + 5))
            }
            _ => return Err("board reveal is out of order"),
        };
        // A response may be lost after the mutation. Retrying a public street
        // returns the same committed cards without regressing the stage.
        self.stage = self.stage.max(want);
        Ok(self.deck[range].to_vec())
    }

    fn reveal_second_run(&mut self, from: engine::Street) -> Result<Vec<u8>, &'static str> {
        if self.stage < DealerStage::River || self.stage >= DealerStage::Settled {
            return Err("second run is available only after the first river");
        }
        if from == engine::Street::Preflop {
            return Err("second run must start at the flop, turn or river");
        }
        if self
            .second_run_from
            .is_some_and(|previous| previous != from)
        {
            return Err("second run cannot change after disclosure");
        }
        self.second_run_from = Some(from);
        let range = second_run_positions(self.seats.len(), from);
        self.deck
            .get(range)
            .map(<[u8]>::to_vec)
            .ok_or("second run exceeds the deck")
    }

    fn insurance_outs(&self, eligible: &[u8], contenders: &[u8]) -> Option<InsuranceOuts> {
        let board_len = match self.stage {
            DealerStage::Flop => 3,
            DealerStage::Turn => 4,
            _ => return None,
        };
        if !(2..=3).contains(&eligible.len())
            || eligible
                .iter()
                .enumerate()
                .any(|(i, seat)| eligible[..i].contains(seat))
        {
            return None;
        }
        let holes = eligible
            .iter()
            .map(|&seat| decode_hole(self.hole_cards(seat)?).ok())
            .collect::<Option<Vec<_>>>()?;
        let board_start = 2 * self.seats.len();
        let cards = deck_cards(self.deck.get(board_start..board_start + board_len)?)?;
        let mut board = engine::hand::BoardCards {
            flop: Some(cards.get(..3)?.try_into().ok()?),
            turn: cards.get(3).copied(),
            river: None,
        };
        let rank = |h: &engine::HoleCards, b: &engine::hand::BoardCards| {
            engine::eval::rank_by_variant(self.variant, h, b)
        };
        let ranks: Vec<_> = holes.iter().map(|hole| rank(hole, &board)).collect();
        let best = ranks.iter().max()?;
        let mut leaders = ranks.iter().enumerate().filter(|(_, r)| *r == best);
        let leader = leaders.next()?.0;
        if leaders.next().is_some() {
            return None;
        }
        if !(2..=3).contains(&contenders.len()) || !eligible.iter().all(|s| contenders.contains(s))
        {
            return None;
        }
        let known: Vec<_> = contenders
            .iter()
            .map(|&seat| decode_hole(self.hole_cards(seat)?).ok())
            .collect::<Option<Vec<_>>>()?
            .iter()
            .flat_map(|hole| hole.as_array())
            .collect();
        let mut outs = Vec::new();
        let mut has_chop = false;
        for card in (0..52)
            .filter(|&id| mental_poker::card_id::contains(self.variant, id))
            .filter_map(mental_poker::card_id::id_to_card)
        {
            if known.contains(&card) || cards.contains(&card) {
                continue;
            }
            if board_len == 3 {
                board.turn = Some(card);
            } else {
                board.river = Some(card);
            }
            let buyer = rank(&holes[leader], &board);
            let opponent = holes
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != leader)
                .map(|(_, hole)| rank(hole, &board))
                .max()?;
            match opponent.cmp(&buyer) {
                std::cmp::Ordering::Greater => outs.push(mental_poker::card_id::card_to_id(card)),
                std::cmp::Ordering::Equal => has_chop = true,
                std::cmp::Ordering::Less => (),
            }
        }
        Some(InsuranceOuts {
            seat: eligible[leader],
            outs,
            has_chop,
        })
    }

    fn reveal_showdown(&mut self, mut seats: Vec<u8>) -> Result<Vec<RevealedSeat>, &'static str> {
        if self.stage < DealerStage::River {
            return Err("showdown is available only after the river");
        }
        seats.sort_unstable();
        seats.dedup();
        if seats.len() < 2 || seats.iter().any(|seat| !self.seats.contains(seat)) {
            return Err("showdown seats must be distinct dealt seats");
        }
        if self
            .showdown_seats
            .as_ref()
            .is_some_and(|previous| previous != &seats)
        {
            return Err("showdown seats cannot change after disclosure");
        }
        self.showdown_seats = Some(seats.clone());
        let mut out = Vec::with_capacity(seats.len());
        for seat in seats {
            let cards = self.hole_cards(seat).ok_or("showdown seat has no cards")?;
            out.push(RevealedSeat { seat, cards });
        }
        self.stage = self.stage.max(DealerStage::Showdown);
        Ok(out)
    }
}

/// A worker-held master seed, its locked deck and when it was drawn.
struct PendingCommit {
    master: [u8; 32],
    locked: mental_poker::pf2::LockedDeck,
    at: tokio::time::Instant,
}

/// Commits older than this without a deal are dropped (the game server voided
/// or crashed between the two phases).
const COMMIT_TTL: Duration = Duration::from_secs(120);

/// Hands with no create or mutating call for this long are dropped (the game
/// server voided or crashed without deleting them). Far above the longest gap
/// between two calls in a live hand: one betting decision with every time-bank
/// extension.
const HAND_IDLE_TTL: Duration = Duration::from_secs(60 * 60);

/// Live hands plus a ticket index, so a hole-socket ticket resolves without
/// scanning every hand. Both maps change only through these methods.
#[derive(Default)]
struct HandTable {
    hands: HashMap<Uuid, SealedHand>,
    tickets: HashMap<String, Uuid>,
}

impl HandTable {
    fn get(&self, hand_id: &Uuid) -> Option<&SealedHand> {
        self.hands.get(hand_id)
    }

    fn contains_key(&self, hand_id: &Uuid) -> bool {
        self.hands.contains_key(hand_id)
    }

    /// Mutable access counts as activity for [`HAND_IDLE_TTL`].
    fn get_mut(&mut self, hand_id: &Uuid) -> Option<&mut SealedHand> {
        let hand = self.hands.get_mut(hand_id)?;
        hand.touched = std::time::Instant::now();
        Some(hand)
    }

    fn by_ticket(&self, ticket: &str) -> Option<(Uuid, &SealedHand)> {
        let hand_id = *self.tickets.get(ticket)?;
        Some((hand_id, self.hands.get(&hand_id)?))
    }

    fn insert(&mut self, hand_id: Uuid, hand: SealedHand) {
        self.remove(&hand_id);
        for ticket in hand.tickets.keys() {
            self.tickets.insert(ticket.clone(), hand_id);
        }
        self.hands.insert(hand_id, hand);
    }

    fn remove(&mut self, hand_id: &Uuid) {
        if let Some(hand) = self.hands.remove(hand_id) {
            for ticket in hand.tickets.keys() {
                self.tickets.remove(ticket);
            }
        }
    }

    fn drop_idle(&mut self, now: std::time::Instant) {
        let idle: Vec<Uuid> = self
            .hands
            .iter()
            .filter(|(_, hand)| now.duration_since(hand.touched) >= HAND_IDLE_TTL)
            .map(|(hand_id, _)| *hand_id)
            .collect();
        for hand_id in idle {
            self.remove(&hand_id);
        }
    }
}

#[derive(Clone)]
struct WorkerState {
    game_verifier: Arc<mental_poker::crypto_real::Ed25519SignatureProvider>,
    internal_token: Arc<str>,
    hands: Arc<RwLock<HandTable>>,
    commits: Arc<RwLock<HashMap<Uuid, PendingCommit>>>,
    hole_connections: Arc<Semaphore>,
}

fn internal_authorized(headers: &HeaderMap, state: &WorkerState) -> bool {
    headers
        .get(INTERNAL_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| constant_time_eq(value.as_bytes(), state.internal_token.as_bytes()))
}

async fn internal_ready(State(state): State<WorkerState>, headers: HeaderMap) -> StatusCode {
    if internal_authorized(&headers, &state) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

async fn create_hand(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    Json(request): Json<CreateHandRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"unauthorized"})),
        )
            .into_response();
    }
    let mut seats = request.seats;
    seats.sort_unstable();
    seats.dedup();
    let mut bot_seats = request.bot_seats;
    bot_seats.sort_unstable();
    bot_seats.dedup();
    if !(2..=9).contains(&seats.len()) || bot_seats.iter().any(|seat| !seats.contains(seat)) {
        return StatusCode::BAD_REQUEST.into_response();
    }

    // A successful create can lose its HTTP response. Replaying that request
    // must recover the original deal, never replace it or fail with hand_exists.
    // Keep lookup and insertion atomic, including concurrent retries.
    let mut hands = state.hands.write().await;
    hands.drop_idle(std::time::Instant::now());
    if let Some(existing) = hands.get(&request.hand_id) {
        if existing.variant != request.variant
            || existing.seats != seats
            || existing.bot_seats != bot_seats
            || existing.client_seeds != request.client_seeds
            || existing.seed_commit != request.seed_commit
        {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"error":"hand_config_mismatch"})),
            )
                .into_response();
        }
        return (StatusCode::OK, Json(existing.create_response())).into_response();
    }

    // Every hand is dealt from its locked deck: the pending commit must be the
    // one the game server announced to the players, not missing (worker
    // restarted after the commit) and not another hand's.
    let committed = state.commits.write().await.remove(&request.hand_id);
    let Some(pending) = committed.filter(|pending| {
        pending.locked.variant() == request.variant
            && pending.locked.commit() == request.seed_commit
    }) else {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"hand_not_committed"})),
        )
            .into_response();
    };
    if request
        .client_seeds
        .keys()
        .any(|seat| !seats.contains(seat) || bot_seats.contains(seat))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok((mut hand, _)) =
        SealedHand::new_committed(request.hand_id, seats, pending, request.client_seeds)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    hand.bot_seats = bot_seats;
    let response = hand.create_response();
    hands.insert(request.hand_id, hand);
    (StatusCode::CREATED, Json(response)).into_response()
}

async fn commit_hand(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    Json(request): Json<CommitHandRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if state.hands.read().await.contains_key(&request.hand_id) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"hand_exists"})),
        )
            .into_response();
    }
    let now = tokio::time::Instant::now();
    {
        let mut commits = state.commits.write().await;
        commits.retain(|_, pending| now.duration_since(pending.at) < COMMIT_TTL);
        // A lost response is replayed with the same commit, never a new seed.
        if let Some(pending) = commits.get(&request.hand_id) {
            if pending.locked.variant() != request.variant {
                return StatusCode::CONFLICT.into_response();
            }
            return Json(CommitHandResponse {
                seed_commit: pending.locked.commit(),
            })
            .into_response();
        }
    }
    // Locking the deck costs milliseconds of CPU: build it off the async
    // workers and without holding the commit map.
    let master = crate::pf_dealing::os_random_32();
    let hand_id = request.hand_id;
    let variant = request.variant;
    let Ok(locked) = tokio::task::spawn_blocking(move || {
        mental_poker::pf2::LockedDeck::for_variant(&master, hand_id, variant)
    })
    .await
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // A concurrent replay may have locked first; every caller gets that one.
    let mut commits = state.commits.write().await;
    let pending = commits.entry(hand_id).or_insert(PendingCommit {
        master,
        locked,
        at: now,
    });
    if pending.locked.variant() != variant {
        return StatusCode::CONFLICT.into_response();
    }
    Json(CommitHandResponse {
        seed_commit: pending.locked.commit(),
    })
    .into_response()
}

async fn reveal_board(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<RevealBoardRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut hands = state.hands.write().await;
    let Some(hand) = hands.get_mut(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match hand.reveal_board(request.street) {
        Ok(cards) => Json(RevealCardsResponse { cards }).into_response(),
        Err(reason) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":reason})),
        )
            .into_response(),
    }
}

async fn reveal_second_run(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<RevealSecondRunRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut hands = state.hands.write().await;
    let Some(hand) = hands.get_mut(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match hand.reveal_second_run(request.from) {
        Ok(cards) => Json(RevealCardsResponse { cards }).into_response(),
        Err(reason) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":reason})),
        )
            .into_response(),
    }
}

async fn insurance_outs(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<InsurancePotRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let hands = state.hands.read().await;
    let Some(hand) = hands.get(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(hand.insurance_outs(&request.eligible, &request.contenders)).into_response()
}

async fn reveal_insurance_holes(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<InsuranceSeatsRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let hands = state.hands.read().await;
    let Some(hand) = hands.get(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let seats = &request.seats;
    if !matches!(hand.stage, DealerStage::Flop | DealerStage::Turn)
        || !(2..=3).contains(&seats.len())
        || seats
            .iter()
            .enumerate()
            .any(|(i, seat)| seats[..i].contains(seat))
    {
        return StatusCode::CONFLICT.into_response();
    }
    match seats
        .iter()
        .map(|&seat| hand.hole_cards(seat))
        .collect::<Option<Vec<_>>>()
    {
        Some(holes) => Json(holes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn reveal_showdown(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<RevealShowdownRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut hands = state.hands.write().await;
    let Some(hand) = hands.get_mut(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match hand.reveal_showdown(request.seats) {
        Ok(seats) => Json(RevealShowdownResponse { seats }).into_response(),
        Err(reason) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":reason})),
        )
            .into_response(),
    }
}

async fn settle_hand(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<CompletedHandRequest>,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut hands = state.hands.write().await;
    let Some(hand) = hands.get_mut(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.commitment != hand.commitment {
        return StatusCode::CONFLICT.into_response();
    }
    // This signed command is issued only after the authoritative game engine has
    // completed the hand.  It intentionally works for both showdowns and
    // fold-arounds: after settlement the game server may persist each owner's
    // cards for private review/coach use, matching a physical cardroom opening
    // the stub after the pot has been awarded.
    hand.stage = DealerStage::Settled;
    Json(final_deck(hand)).into_response()
}

async fn delete_hand(
    State(state): State<WorkerState>,
    Path(hand_id): Path<Uuid>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED;
    }
    state.hands.write().await.remove(&hand_id);
    state.commits.write().await.remove(&hand_id);
    StatusCode::NO_CONTENT
}

async fn hole_ws(State(state): State<WorkerState>, ws: WebSocketUpgrade) -> impl IntoResponse {
    let Ok(permit) = state.hole_connections.clone().try_acquire_owned() else {
        static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let refused = REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if refused.is_power_of_two() {
            let limit = hole_connection_limit(crate::admission::global_admission_config());
            tracing::warn!(refused, limit, "sealed_dealer_connection_limit");
        }
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(512)
        .max_frame_size(512)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            deliver_holes(socket, state).await;
        })
        .into_response()
}

async fn hole_delivery(state: &WorkerState, ticket: &str) -> Option<HoleDelivery> {
    let hands = state.hands.read().await;
    let (hand_id, hand) = hands.by_ticket(ticket)?;
    let seat = *hand.tickets.get(ticket)?;
    Some(HoleDelivery {
        hand_id,
        seat,
        cards: hand.hole_cards(seat)?,
        commitment: hand.commitment.clone(),
    })
}

/// The same ticket exchange as one HTTP request. A browser whose network
/// stalls new connections can still send it on the HTTP/2 connection it
/// already holds, where a WebSocket needs a fresh handshake.
async fn hole_post(State(state): State<WorkerState>, body: Body) -> axum::response::Response {
    let Ok(_permit) = state.hole_connections.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let raw = match tokio::time::timeout(HOLE_DELIVERY_TIMEOUT, to_bytes(body, 512)).await {
        Ok(Ok(raw)) => raw,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let Some(auth) = sealed_wire::decode_ticket(&raw) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(delivery) = hole_delivery(&state, &auth.ticket).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(encoded) = sealed_wire::encode_delivery(&delivery) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Marked before the reply leaves: a player who has seen the cards must not
    // be able to void the hand.
    if let Some(hand) = state.hands.write().await.get_mut(&delivery.hand_id) {
        hand.delivered_seats.insert(delivery.seat);
    }
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        encoded,
    )
        .into_response()
}

/// One socket serves every hand of a seated player: each protobuf binary frame is a
/// ticket, answered with that seat's hole cards (or an error frame). Opening a
/// fresh connection per hand cost a TCP + TLS + WebSocket handshake before
/// every deal.
async fn deliver_holes(mut socket: WebSocket, state: WorkerState) {
    let mut misses = 0u8;
    // Absolute deadline: only a valid ticket extends it, never control frames,
    // unknown tickets or keepalives. A frame that was already buffered is not
    // processed after expiry, and every write is bounded by it too.
    let mut deadline = tokio::time::Instant::now() + HOLE_DELIVERY_TIMEOUT;
    let mut keepalive =
        tokio::time::interval_at(tokio::time::Instant::now() + HOLE_KEEPALIVE, HOLE_KEEPALIVE);
    let expired = |deadline| tokio::time::Instant::now() >= deadline;
    loop {
        let raw = tokio::select! {
            _ = keepalive.tick() => {
                if expired(deadline)
                    || !matches!(
                        tokio::time::timeout_at(deadline, socket.send(Message::Ping(Vec::new()))).await,
                        Ok(Ok(()))
                    )
                {
                    break;
                }
                continue;
            }
            frame = tokio::time::timeout_at(deadline, socket.recv()) => match frame {
                Ok(Some(Ok(Message::Binary(raw)))) => Some(raw),
                Ok(Some(Ok(Message::Text(_)))) => None,
                Ok(Some(Err(_))) => break,
                _ if expired(deadline) => break,
                Ok(Some(Ok(Message::Close(_)))) => {
                    // Reading Close queues the peer's reply. Sending another
                    // Close instead would fail and drop the queued response.
                    let _ = tokio::time::timeout(
                        crate::ws::WS_PRIORITY_TERMINATION_FLUSH_GRACE,
                        socket.flush(),
                    )
                    .await;
                    return;
                }
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                _ => break,
            },
        };
        let auth = if expired(deadline) {
            None
        } else {
            raw.as_deref().and_then(sealed_wire::decode_ticket)
        };
        let Some(auth) = auth else {
            break;
        };
        let Some(delivery) = hole_delivery(&state, &auth.ticket).await else {
            misses += 1;
            if misses >= HOLE_MAX_MISSES
                || expired(deadline)
                || !matches!(
                    tokio::time::timeout_at(
                        deadline,
                        socket.send(Message::Binary(sealed_wire::encode_unknown_ticket())),
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                break;
            }
            continue;
        };
        misses = 0;
        deadline = tokio::time::Instant::now() + HOLE_IDLE_TIMEOUT;
        let Some(encoded) = sealed_wire::encode_delivery(&delivery) else {
            break;
        };
        if !matches!(
            tokio::time::timeout_at(deadline, socket.send(Message::Binary(encoded))).await,
            Ok(Ok(()))
        ) {
            break;
        }
        // This flag is the authoritative answer to delivery_received.
        if let Some(hand) = state.hands.write().await.get_mut(&delivery.hand_id) {
            hand.delivered_seats.insert(delivery.seat);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close()).await;
}

async fn delivery_received(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    Path((hand_id, seat)): Path<(Uuid, u8)>,
) -> axum::response::Response {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let hands = state.hands.read().await;
    let Some(hand) = hands.get(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !hand.seats.contains(&seat) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(hand.delivered_seats.contains(&seat)).into_response()
}

// Bots receive only their own cards, never the remaining deck or human holes.
async fn bot_hole(
    State(state): State<WorkerState>,
    headers: HeaderMap,
    Path((hand_id, seat)): Path<(Uuid, u8)>,
) -> axum::response::Response {
    if !internal_authorized(&headers, &state) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let hands = state.hands.read().await;
    let Some(hand) = hands.get(&hand_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !hand.bot_seats.contains(&seat) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match hand.hole_cards(seat) {
        Some(cards) => Json(cards).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn run_worker(
    addr: SocketAddr,
    internal_token: String,
    verifying_key: [u8; 32],
) -> std::io::Result<()> {
    let state = WorkerState {
        game_verifier: Arc::new(authorization::verifier(&verifying_key)?),
        internal_token: Arc::from(internal_token),
        hands: Arc::new(RwLock::new(HandTable::default())),
        commits: Arc::new(RwLock::new(HashMap::new())),
        hole_connections: Arc::new(Semaphore::new(hole_connection_limit(
            crate::admission::global_admission_config(),
        ))),
    };
    let app = worker_router(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await
}

fn worker_router(state: WorkerState) -> Router {
    Router::new()
        .route("/internal/readyz", get(internal_ready))
        .route("/internal/hands", post(create_hand))
        .route("/internal/commits", post(commit_hand))
        .route("/internal/hands/:hand_id/bots/:seat", post(bot_hole))
        .route(
            "/internal/hands/:hand_id/deliveries/:seat",
            get(delivery_received),
        )
        .route("/internal/hands/:hand_id/board", post(reveal_board))
        .route("/internal/hands/:hand_id/showdown", post(reveal_showdown))
        .route(
            "/internal/hands/:hand_id/insurance-outs",
            post(insurance_outs),
        )
        .route(
            "/internal/hands/:hand_id/insurance-reveal",
            post(reveal_insurance_holes),
        )
        .route(
            "/internal/hands/:hand_id/second-run",
            post(reveal_second_run),
        )
        .route("/internal/hands/:hand_id/settle", post(settle_hand))
        .route("/internal/hands/:hand_id", delete(delete_hand))
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT }))
        .route("/ws", get(hole_ws).post(hole_post))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            authorization::guard,
        ))
        .with_state(state)
}

#[derive(Clone)]
pub struct SealedDealerClient {
    base_url: Arc<str>,
    internal_token: Arc<str>,
    http: reqwest::Client,
}

impl SealedDealerClient {
    pub fn new(base_url: impl Into<String>, internal_token: impl Into<String>) -> Self {
        Self {
            base_url: Arc::from(base_url.into().trim_end_matches('/')),
            internal_token: Arc::from(internal_token.into()),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("sealed dealer HTTP client"),
        }
    }

    fn request(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header(INTERNAL_TOKEN_HEADER, self.internal_token.as_ref())
    }

    async fn send_with_retry(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, String> {
        let mut last_error = "sealed dealer request failed".to_string();
        for attempt in 0..DEALER_REQUEST_ATTEMPTS {
            let cloned = request
                .try_clone()
                .ok_or_else(|| "sealed dealer request is not replayable".to_string())?;
            let mut signed = cloned.build().map_err(|e| e.to_string())?;
            authorization::sign(&mut signed)?;
            match self.http.execute(signed).await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response)
                    if response.status().is_server_error()
                        && attempt + 1 < DEALER_REQUEST_ATTEMPTS =>
                {
                    last_error = format!("sealed dealer returned {}", response.status());
                }
                Ok(response) => return response.error_for_status().map_err(|e| e.to_string()),
                Err(error) if attempt + 1 < DEALER_REQUEST_ATTEMPTS => {
                    last_error = error.to_string();
                }
                Err(error) => return Err(error.to_string()),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(last_error)
    }

    pub async fn create_hand(
        &self,
        request: &CreateHandRequest,
    ) -> Result<CreateHandResponse, String> {
        self.send_with_retry(
            self.request(self.http.post(format!("{}/internal/hands", self.base_url)))
                .json(request),
        )
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn commit_hand(
        &self,
        hand_id: Uuid,
        variant: engine::PokerVariant,
    ) -> Result<[u8; 32], String> {
        let response: CommitHandResponse = self
            .send_with_retry(
                self.request(
                    self.http
                        .post(format!("{}/internal/commits", self.base_url)),
                )
                .json(&CommitHandRequest { hand_id, variant }),
            )
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(response.seed_commit)
    }

    pub async fn delivery_received(&self, hand_id: Uuid, seat: u8) -> Result<bool, String> {
        self.send_with_retry(self.request(self.http.get(format!(
            "{}/internal/hands/{hand_id}/deliveries/{seat}",
            self.base_url
        ))))
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn bot_hole(&self, hand_id: Uuid, seat: u8) -> Result<[u8; 2], String> {
        let response = self
            .send_with_retry(self.request(self.http.post(format!(
                "{}/internal/hands/{hand_id}/bots/{seat}",
                self.base_url
            ))))
            .await?;
        response.json().await.map_err(|e| e.to_string())
    }

    pub async fn reveal_board(
        &self,
        hand_id: Uuid,
        street: engine::Street,
    ) -> Result<Vec<u8>, String> {
        let response: RevealCardsResponse = self
            .send_with_retry(
                self.request(
                    self.http
                        .post(format!("{}/internal/hands/{hand_id}/board", self.base_url)),
                )
                .json(&RevealBoardRequest { street }),
            )
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(response.cards)
    }

    pub async fn reveal_second_run(
        &self,
        hand_id: Uuid,
        from: engine::Street,
    ) -> Result<Vec<u8>, String> {
        let response: RevealCardsResponse = self
            .send_with_retry(
                self.request(self.http.post(format!(
                    "{}/internal/hands/{hand_id}/second-run",
                    self.base_url
                )))
                .json(&RevealSecondRunRequest { from }),
            )
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(response.cards)
    }

    /// Deal the second run of a run-twice runout into `hand` once its first
    /// board is complete. A no-op for an ordinary single runout.
    pub async fn deal_second_run(
        &self,
        hand_id: Uuid,
        hand: &mut engine::GameHand,
    ) -> Result<(), String> {
        if !hand.second_run_pending() || !hand.is_done() {
            return Ok(());
        }
        let from = hand
            .run_twice_from()
            .ok_or("second run has no start street")?;
        let ids = self.reveal_second_run(hand_id, from).await?;
        let cards = deck_cards(&ids).ok_or("invalid sealed second-run card")?;
        hand.inject_second_run(&cards).map_err(|e| format!("{e:?}"))
    }

    pub async fn reveal_showdown(
        &self,
        hand_id: Uuid,
        seats: Vec<u8>,
    ) -> Result<Vec<RevealedSeat>, String> {
        let response: RevealShowdownResponse = self
            .send_with_retry(
                self.request(self.http.post(format!(
                    "{}/internal/hands/{hand_id}/showdown",
                    self.base_url
                )))
                .json(&RevealShowdownRequest { seats }),
            )
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(response.seats)
    }

    pub async fn finish_and_settle(
        &self,
        hand_id: Uuid,
        commitment: &str,
        hand: &mut engine::GameHand,
    ) -> Result<(engine::game::HandResult, FinalDeckResponse), String> {
        // No HTTP request or completion signature is produced for a live hand,
        // a non-blind hand, or an unresolved contested showdown.
        let result = hand.finish_blind().map_err(|e| format!("{e:?}"))?;
        let deck = self
            .send_with_retry(
                self.request(
                    self.http
                        .post(format!("{}/internal/hands/{hand_id}/settle", self.base_url)),
                )
                .json(&CompletedHandRequest {
                    commitment: commitment.into(),
                }),
            )
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok((result, deck))
    }

    pub async fn delete_hand(&self, hand_id: Uuid) {
        let _ = self
            .send_with_retry(
                self.request(
                    self.http
                        .delete(format!("{}/internal/hands/{hand_id}", self.base_url)),
                ),
            )
            .await;
    }
}

static CLIENT: OnceLock<SealedDealerClient> = OnceLock::new();

pub fn client() -> Result<&'static SealedDealerClient, &'static str> {
    CLIENT.get().ok_or("sealed dealer is not configured")
}

pub fn public_ws_endpoint() -> Result<&'static str, &'static str> {
    client()?;
    Ok("/sealed-dealer/ws")
}

fn local_worker_addr() -> Result<SocketAddr, String> {
    std::env::var("SEALED_DEALER_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3012".to_string())
        .parse()
        .map_err(|e| format!("invalid SEALED_DEALER_ADDR: {e}"))
}

/// The environment-only part of [`launch`]: the same parsers,
/// without installing an authority, spawning the worker or opening sockets.
/// The release preflight runs it before the predecessor is drained.
pub fn validate_config() -> Result<(), String> {
    local_worker_addr()?;
    Ok(())
}

/// Launch the sibling dealer on loopback. The returned child guard lives as long as the main
/// server; dropping it kills only the worker launched by this process.
pub async fn launch() -> Result<tokio::process::Child, String> {
    let addr = local_worker_addr()?;
    let mut raw_token = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw_token);
    let worker_credential = URL_SAFE_NO_PAD.encode(raw_token);
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = tokio::process::Command::new(executable);
    command
        .arg("--sealed-dealer-worker")
        .env("SEALED_DEALER_ADDR", addr.to_string())
        .env("SEALED_DEALER_INTERNAL_TOKEN", &worker_credential)
        .env(
            "SEALED_DEALER_GAME_VERIFY_KEY",
            hex::encode(authorization::game_authority().public_key()),
        )
        .env_remove("SEALED_DEALER_GAME_SIGNING_KEY")
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| format!("start sealed dealer: {e}"))?;
    let client_addr = if addr.ip().is_unspecified() {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    } else {
        addr
    };
    let base_url = format!("http://{client_addr}");
    // A surviving worker from an earlier server can still answer /healthz.
    // Prove this is the worker we launched, using its fresh internal token.
    let health_url = format!("{base_url}/internal/readyz");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Err(format!(
                "sealed dealer exited before becoming ready at {addr}: {status}"
            ));
        }
        let mut request = http
            .get(&health_url)
            .header(INTERNAL_TOKEN_HEADER, &worker_credential)
            .build()
            .map_err(|e| e.to_string())?;
        authorization::sign(&mut request)?;
        let healthy = http
            .execute(request)
            .await
            .is_ok_and(|response| response.status().is_success());
        if healthy {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!(
                    "sealed dealer exited before becoming ready at {addr}: {status}"
                ));
            }
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("sealed dealer did not become ready at {addr}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    CLIENT
        .set(SealedDealerClient::new(base_url, worker_credential))
        .map_err(|_| "sealed dealer configured twice")?;
    Ok(child)
}

/// The outcome of the pre-deal seed exchange for a committed hand.
#[derive(Debug, Clone)]
pub struct SeedCommitInput {
    pub seed_commit: [u8; 32],
    pub client_seeds: BTreeMap<u8, [u8; 32]>,
    pub withheld_seats: Vec<u8>,
}

/// Per-hand capabilities. This never contains the undealt deck or human holes.
pub struct ActiveHand {
    pub deal: CreateHandResponse,
    /// The commit players saw and the exchange outcome.
    commit: SeedCommitInput,
    pub bot_holes: HashMap<u8, engine::HoleCards>,
    pub endpoint: String,
    pub hand_id: Uuid,
    sent_connections: tokio::sync::Mutex<HashMap<Uuid, u64>>,
    seats: Vec<u8>,
    /// Human user -> seat for the users actually dealt into this hand, taken
    /// when the hand is created. A mid-hand joiner who binds a bot-filled or
    /// vacated seat is absent here, so it never receives that seat's ticket.
    dealt_users: HashMap<Uuid, u8>,
    client: SealedDealerClient,
}

impl ActiveHand {
    pub async fn create(
        hand_id: Uuid,
        variant: engine::PokerVariant,
        dealt_seats: &[u8],
        bots: &std::collections::HashSet<u8>,
        users: &HashMap<Uuid, u8>,
        commit: SeedCommitInput,
    ) -> Result<Self, String> {
        let client = client()?.clone();
        let endpoint = public_ws_endpoint()?.to_string();
        let client_seeds = commit.client_seeds.clone();
        let mut seats = dealt_seats.to_vec();
        seats.sort_unstable();
        let dealt_users = users
            .iter()
            .filter(|(_, seat)| seats.contains(seat) && !bots.contains(seat))
            .map(|(&uid, &seat)| (uid, seat))
            .collect();
        let deal = client
            .create_hand(&CreateHandRequest {
                hand_id,
                variant,
                seats: seats.clone(),
                bot_seats: bots.iter().copied().filter(|s| seats.contains(s)).collect(),
                client_seeds,
                seed_commit: commit.seed_commit,
            })
            .await?;
        let mut bot_holes = HashMap::new();
        for seat in bots.iter().filter(|s| seats.contains(s)) {
            let cards = match client.bot_hole(hand_id, *seat).await.and_then(decode_hole) {
                Ok(cards) => cards,
                Err(e) => {
                    client.delete_hand(hand_id).await;
                    return Err(e);
                }
            };
            bot_holes.insert(*seat, cards);
        }
        Ok(Self {
            deal,
            commit,
            bot_holes,
            endpoint,
            hand_id,
            seats,
            dealt_users,
            client,
            sent_connections: Default::default(),
        })
    }

    /// Phase one: obtain the dealer's seed commitment for `hand_id`.
    pub async fn commit(hand_id: Uuid, variant: engine::PokerVariant) -> Result<[u8; 32], String> {
        client()?.commit_hand(hand_id, variant).await
    }

    pub fn ticket(&self, seat: u8) -> Option<crate::protocol::ServerMsg> {
        let ticket = self.deal.tickets.iter().find(|t| t.seat == seat)?;
        Some(crate::protocol::ServerMsg::SealedDealTicket {
            hand_id: self.hand_id,
            seat,
            ticket: ticket.ticket.clone(),
            endpoint: self.endpoint.clone(),
            commitment: self.deal.commitment.clone(),
        })
    }

    pub async fn sync_tickets(
        &self,
        users: &HashMap<Uuid, u8>,
        conns: &tokio::sync::Mutex<HashMap<Uuid, crate::session_registry::WsSender>>,
    ) {
        let recipients: Vec<_> = conns
            .lock()
            .await
            .iter()
            .map(|(&uid, c)| (uid, c.conn_id, c.tx.clone()))
            .collect();
        let mut sent = self.sent_connections.lock().await;
        for (uid, conn_id, tx) in recipients {
            if sent.get(&uid) == Some(&conn_id) {
                continue;
            }
            // Only a user dealt into this hand who still holds that seat gets a
            // ticket. The live map also holds mid-hand joiners bound to a
            // bot-filled or vacated seat; that seat's cards are not theirs.
            let Some(&seat) = self.dealt_users.get(&uid) else {
                continue;
            };
            if users.get(&uid) != Some(&seat)
                || crate::runtime_checkpoint::replaced_during_hand(seat)
            {
                continue;
            }
            let Some(msg) = self.ticket(seat) else {
                continue;
            };
            if let Ok(json) = serde_json::to_string(&msg) {
                if crate::runtime_checkpoint::try_send(&tx, crate::outbound::Outbound::Text(json))
                    .is_ok()
                {
                    sent.insert(uid, conn_id);
                }
            }
        }
    }

    pub async fn can_void_delivery(&self, seat: u8) -> bool {
        self.seats.contains(&seat)
            && !self.bot_holes.contains_key(&seat)
            && self.client.delivery_received(self.hand_id, seat).await.ok() == Some(false)
    }

    pub async fn insurance_outs(
        &self,
        eligible: Vec<u8>,
        contenders: Vec<u8>,
    ) -> Result<Option<InsuranceOuts>, String> {
        let request = self.client.request(self.client.http.post(format!(
            "{}/internal/hands/{}/insurance-outs",
            self.client.base_url, self.hand_id
        )));
        self.client
            .send_with_retry(request.json(&InsurancePotRequest {
                eligible,
                contenders,
            }))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn reveal_insurance_holes(
        &self,
        seats: Vec<u8>,
    ) -> Result<Vec<[engine::Card; 2]>, String> {
        let request = self.client.request(self.client.http.post(format!(
            "{}/internal/hands/{}/insurance-reveal",
            self.client.base_url, self.hand_id
        )));
        let holes: Vec<[u8; 2]> = self
            .client
            .send_with_retry(request.json(&InsuranceSeatsRequest { seats }))
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        holes
            .into_iter()
            .map(|h| Ok(decode_hole(h)?.as_array()))
            .collect()
    }

    /// Reveal one street; coordinators choose when to publish its snapshot.
    pub async fn advance_street(&self, hand: &mut engine::GameHand) -> Result<(), String> {
        let Some(street) = hand.pending_board_street() else {
            return Ok(());
        };
        let ids = self.client.reveal_board(self.hand_id, street).await?;
        let cards = deck_cards(&ids).ok_or("invalid sealed board")?;
        hand.inject_board_for_street(&cards)
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    }

    pub async fn advance(&self, hand: &mut engine::GameHand) -> Result<(), String> {
        while hand.pending_board_street().is_some() {
            self.advance_street(hand).await?;
        }
        Ok(())
    }

    /// Settle the hand and release the dealer's copy once it has settled (an
    /// earlier failure leaves deletion to the caller's void path). Also returns
    /// the verified dealing secrets of the committed hand.
    pub async fn finish(
        &self,
        hand: &mut engine::GameHand,
    ) -> Result<(engine::game::HandResult, crate::pf_dealing::PfSecrets), String> {
        self.client.deal_second_run(self.hand_id, hand).await?;
        let contenders: Vec<_> = hand
            .seats()
            .iter()
            .filter(|s| !s.folded)
            .map(|s| (s.player_id, s.seat))
            .collect();
        if contenders.len() >= 2 {
            let reveals = self
                .client
                .reveal_showdown(self.hand_id, contenders.iter().map(|(_, s)| *s).collect())
                .await?;
            for reveal in reveals {
                let pid = contenders
                    .iter()
                    .find(|(_, s)| *s == reveal.seat)
                    .ok_or("invalid showdown seat")?
                    .0;
                hand.inject_showdown_reveal(pid, decode_hole(reveal.cards)?)
                    .map_err(|e| format!("{e:?}"))?;
            }
        }
        let (mut result, deck) = self
            .client
            .finish_and_settle(self.hand_id, &self.deal.commitment, hand)
            .await?;
        validate_final_deck(self.hand_id, hand.variant(), &self.deal.commitment, &deck)?;
        check_settled_cards(&self.seats, &deck.cards, &result, |pid| {
            hand.seats()
                .iter()
                .find(|s| s.player_id == pid)
                .map(|s| s.seat)
        })?;
        // The dealer's copy is done once it has settled: release it while the
        // commitment is re-derived locally instead of after it, one round trip sooner.
        let verify = verified_reveal(self.hand_id, hand.variant(), self.commit.seed_commit, &deck);
        let (verified, ()) = tokio::join!(verify, self.delete());
        let mut pf = verified?;
        if pf.client_seeds != self.commit.client_seeds {
            return Err("sealed dealer mixed different player seeds".into());
        }
        pf.dealt_seats = self.seats.clone();
        pf.withheld_seats = self.commit.withheld_seats.clone();
        result.deck_seed = deck.seed;
        for seat in hand.seats() {
            if result
                .showdown
                .iter()
                .any(|s| s.player_id == seat.player_id)
            {
                continue;
            }
            let i = self
                .seats
                .iter()
                .position(|s| *s == seat.seat)
                .ok_or("missing dealt seat")?;
            result.folded_hole_cards.insert(
                seat.player_id.inner(),
                decode_hole([deck.cards[i], deck.cards[i + self.seats.len()]])?,
            );
        }
        Ok((result, pf))
    }

    pub async fn delete(&self) {
        self.client.delete_hand(self.hand_id).await;
    }
}

/// The cards of a dealer deck given as `mental_poker::card_id` ids, in deal
/// order. `None` if any id is invalid.
pub fn deck_cards(ids: &[u8]) -> Option<Vec<engine::Card>> {
    ids.iter()
        .copied()
        .map(mental_poker::card_id::id_to_card)
        .collect()
}

fn decode_hole(ids: [u8; 2]) -> Result<engine::HoleCards, String> {
    if ids[0] == ids[1] {
        return Err("duplicate hole card".into());
    }
    let a = mental_poker::card_id::id_to_card(ids[0]).ok_or("invalid hole card")?;
    let b = mental_poker::card_id::id_to_card(ids[1]).ok_or("invalid hole card")?;
    Ok(engine::HoleCards::new(a, b))
}

/// Private review material is assembled only after the hand finishes.
pub fn completed_holes(result: &engine::game::HandResult) -> HashMap<u64, [engine::Card; 2]> {
    let mut holes: HashMap<_, _> = result
        .folded_hole_cards
        .iter()
        .map(|(&pid, h)| (pid, h.as_array()))
        .collect();
    holes.extend(
        result
            .showdown
            .iter()
            .map(|s| (s.player_id.inner(), s.hole_cards.as_array())),
    );
    holes
}

#[cfg(test)]
mod insurance_tests {
    use super::*;

    fn id(card: &str) -> u8 {
        mental_poker::card_id::card_to_id(engine::card::parse_card(card).unwrap())
    }

    fn turn(cards: &[&str]) -> SealedHand {
        let hand_id = Uuid::new_v4();
        let master = [7; 32];
        let seats = (0..(cards.len() as u8 - 4) / 2).collect();
        let pending = PendingCommit {
            master,
            locked: mental_poker::pf2::LockedDeck::for_variant(
                &master,
                hand_id,
                engine::PokerVariant::Holdem,
            ),
            at: tokio::time::Instant::now(),
        };
        let (mut hand, _) =
            SealedHand::new_committed(hand_id, seats, pending, BTreeMap::new()).unwrap();
        let prefix: Vec<_> = cards.iter().map(|card| id(card)).collect();
        hand.deck.retain(|card| !prefix.contains(card));
        hand.deck.splice(..0, prefix);
        hand.stage = DealerStage::Turn;
        hand
    }

    #[test]
    fn insurance_eight_outs_excludes_full_house_and_ignores_future_order() {
        let mut hand = turn(&["6d", "8c", "9d", "Kc", "4s", "6c", "3c", "9s"]);
        let quote = hand.insurance_outs(&[0, 1], &[0, 1]).unwrap();
        assert_eq!(quote.seat, 0);
        assert_eq!(quote.outs.len(), 8);
        assert!(!quote.outs.contains(&id("9c")));
        hand.deck[8..].reverse();
        assert_eq!(
            hand.insurance_outs(&[0, 1], &[0, 1]).unwrap().outs,
            quote.outs
        );
    }

    #[test]
    fn insurance_chop_is_excluded_and_public_third_hand_blocks_side_pot_outs() {
        let hand = turn(&["Ah", "Kh", "Ad", "Kd", "2s", "3h", "4d", "5c"]);
        let quote = hand.insurance_outs(&[0, 1], &[0, 1]).unwrap();
        assert!(quote.has_chop);
        assert!(!quote.outs.contains(&id("Ac")));
        let hand = turn(&["6d", "8c", "2c", "9d", "Kc", "2h", "4s", "6c", "3c", "9s"]);
        let quote = hand.insurance_outs(&[0, 1], &[0, 1, 2]).unwrap();
        assert_eq!(quote.outs.len(), 7);
        assert!(!quote.outs.contains(&id("2c")));
    }
}

#[cfg(test)]
mod capacity_tests {
    use super::*;
    use crate::admission::AdmissionConfig;

    #[test]
    fn dealer_covers_admitted_players_and_returns_and_stays_bounded() {
        assert_eq!(hole_connection_limit(&AdmissionConfig::default()), 16_384);
        let config = AdmissionConfig {
            max_ws_connections: 100_000,
            ws_returning_reserve: 1024,
            ..Default::default()
        };
        let sockets = Semaphore::new(hole_connection_limit(&config));
        let players = sockets.try_acquire_many(100_000).unwrap();
        let _returning = sockets.try_acquire_many(1024).unwrap();
        assert!(sockets.try_acquire().is_err());
        drop(players);
        assert_eq!(sockets.available_permits(), 100_000);
    }
}
