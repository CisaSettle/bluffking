//! The solo engine: instant gold-bean games played on their lobby page
//! (轮盘, 老虎机, 水果机, 弹珠机, 抓娃娃, 叫牌/弃牌, 幸运抽奖, 2048).
//!
//! A game is a rules module implementing [`SoloGame`] plus ONE line in
//! [`crate::games::SOLO`]. The routes `POST /api/solo/<id>/play`,
//! `GET /api/solo/<id>/profile`, `POST /api/solo/<id>/receipt` and
//! `POST /api/solo/<id>/complete` (and `GET /api/solo/<id>/history`, see [`history`])
//! are derived from that line. Every POST body
//! carries `owner` and `request_id` (and may name its `game`); every receipt
//! carries `owner`, `game`, `request_id` and the game's own fields.
//!
//! # One play: one request, executed in memory, written to SQL behind
//!
//! 1. The engine answers a matching replay from memory or the ledger. For
//!    a new play it validates the stake ([`SoloGame::stake`]), draws ([`SoloGame::draw`]) and
//!    admits stake and payout as ONE pending effect through the bean
//!    authority's [`crate::beans_read_memory::accept_effect`] — the primitive
//!    lottery prizes use. In that critical section the ledger job enters a
//!    bounded queue; a full queue answers `503 beans_busy` and nothing waits.
//!    The reply leaves at once; wallet sockets are notified by the authority.
//! 2. The batch writer ([`writer`]) commits every queued play (up to 512) in
//!    one business transaction: one `wallet_ledger` play row per play
//!    (`reason = 'play'`, `game` = the slug, `detail` = the game's outcome,
//!    [`crate::bean_ledger::SOLO_BATCH_SQL`]) with `balance_after` chained
//!    from the locked wallet row, and one wallet update per player. Then
//!    each effect is durable.
//!
//! # Guarantees
//!
//! * Exact ledger: an accepted play commits exactly once or never. A
//!   duplicate `(record_id, user)` key is detected and abandoned; a
//!   lost COMMIT acknowledgement is resolved by the rows' transaction id.
//! * A pending credit is not spendable until durable (the lottery rule), so a
//!   crash — which voids the accepted, uncommitted tail of plays, each as a
//!   whole (debit and credit together) — never funded anything else.
//! * Idempotency by `(player, request_id)`: pending plays and the receipts
//!   the bean read model keeps ([`Keep`]) answer from memory; a client resend
//!   (`retry: true`) that memory no longer holds answers from the ledger.
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use futures::future::BoxFuture;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    api_resources::OperationPath as Path, app_state::AppState, auth::middleware::AuthUser,
};

mod engine;
mod history;
mod writer;

pub mod casual;
pub mod claw;
pub mod fruit;
pub mod marbles;
pub mod roulette;
pub mod slots;

/// A refused request: HTTP status and the wire `error` code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub code: &'static str,
}

impl Refusal {
    pub const fn new(status: StatusCode, code: &'static str) -> Self {
        Self { status, code }
    }
    pub const fn invalid(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }
    pub const fn conflict(code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }
    pub(crate) const fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "beans_unavailable")
    }
    /// The ledger queue is full or an entry is not durable yet: resend.
    pub(crate) const fn busy() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "beans_busy")
    }
    fn response(self) -> Response {
        crate::handlers::respond::error_code(self.status, self.code)
    }
}

/// What a play stakes.
#[derive(Clone, Copy, Debug)]
pub struct Stake {
    pub amount: i64,
    /// All-in: the spendable balance the client saw. The play is refused
    /// (`balance_changed`) if the balance changed before admission.
    pub all_in: Option<i64>,
}

impl Stake {
    pub const fn of(amount: i64) -> Self {
        Self {
            amount,
            all_in: None,
        }
    }
}

/// One drawn result.
#[derive(Debug)]
pub struct Outcome {
    /// Beans paid back, the stake included (0 for a loss).
    pub payout: i64,
    /// Counts as a won hand on the wallet.
    pub won: bool,
    /// The outcome stored as the ledger row's `detail` (an object). The
    /// engine adds `request_id`.
    pub meta: Value,
}

impl Outcome {
    /// Won when the payout exceeds the stake.
    pub fn paid(payout: i64, stake: i64, meta: Value) -> Self {
        Self {
            payout,
            won: payout > stake,
            meta,
        }
    }
}

/// How the bean read model keeps a game's committed receipts in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Only the newest (a cabinet: the profile shows the last result).
    Newest,
    /// Every receipt (an entry a later request refers to, like a 2048 board).
    Every,
}

/// The rules of one instant gold-bean game. No SQL, no await, no wallet: the
/// engine owns admission, idempotency, persistence and the wire envelope.
pub trait SoloGame: Send + Sync + 'static {
    /// Registry id, ledger slug (`wallet_ledger.game`) and route segment.
    const ID: &'static str;
    const KEEP: Keep = Keep::Newest;
    const FAIR_DRAW: bool = false;
    /// A later credit can join a play ([`SoloGame::follow_up`]).
    const FOLLOW_UP: bool = false;
    /// Wire codes this game's client knows.
    const OWNER_CHANGED: &'static str = "identity_changed";
    const REQUEST_CONFLICT: &'static str = "request_id_conflict";
    const NOT_FOUND: &'static str = "receipt_not_found";
    /// The request body without `owner`, `request_id` and `retry`.
    type Play: DeserializeOwned + Send + Sync + 'static;

    /// The ledger receipt id of a request (with the player, its idempotency key).
    fn record_id(user: Uuid, request: Uuid) -> Uuid {
        crate::beans::solo_record_id(Self::ID, user, request)
    }
    /// Validates and prices a new play under the current game rules.
    fn stake(play: &Self::Play) -> Result<Stake, Refusal>;
    /// Whether a stored receipt (`detail` plus `game`, `unit`) is this same
    /// request (a resend). `meta` below is always such a receipt.
    fn same_play(play: &Self::Play, meta: &Value) -> bool;
    /// Draws one result for `stake` beans. `previous` is the player's newest
    /// receipt `meta` of this game (accepted or committed).
    fn draw(
        _play: &Self::Play,
        _stake: i64,
        _previous: Option<&Value>,
        _rng: &mut dyn rand::RngCore,
    ) -> Result<Outcome, Refusal> {
        Err(Refusal::invalid("invalid_bet"))
    }
    fn committed_draw(
        _play: &Self::Play,
        _stake: i64,
        _previous: Option<&Value>,
        _entropy: &mut draw_games::proof::Entropy,
    ) -> Result<Outcome, Refusal> {
        Err(Refusal::invalid("invalid_bet"))
    }
    /// The wire receipt from a stored `meta`; `balance` is the wallet balance.
    fn reply(meta: &Value, balance: i64) -> Value;
    /// What 战绩 shows of a stored play whose posting moved `delta` beans, with
    /// the stake as `bet`; `None` while its outcome is not revealed yet.
    fn record(detail: &Value, _delta: i64) -> Option<Value> {
        let mut shown = detail.clone();
        shown.as_object_mut()?.retain(|key, _| {
            ["bet", "play", "number", "wagers", "cell", "lucky"].contains(&key.as_str())
        });
        Some(shown)
    }
    /// Game fields of the profile beside `owner`, `balance`,
    /// `available_balance` and `latest`.
    fn profile() -> Value {
        json!({})
    }
    /// A later credit on a durable play (`POST …/complete`, e.g. a solved
    /// 2048 board): the beans and the `reward` value stored with it. At most
    /// once per play; the engine keys and posts it.
    fn follow_up(_entry: &Value, _body: Value) -> Result<(i64, Value), Refusal> {
        Err(Refusal::new(StatusCode::NOT_FOUND, Self::NOT_FOUND))
    }
}

type Handler = fn(AppState, Uuid, Bytes) -> BoxFuture<'static, Response>;
type Profile = fn(AppState, Uuid) -> BoxFuture<'static, Response>;

/// One registered solo game ([`register`]).
#[derive(Clone, Copy)]
pub struct Registration {
    pub id: &'static str,
    pub keep: Keep,
    fair_draw: bool,
    follow_up: bool,
    record: fn(&Value, i64) -> Option<Value>,
    play: Handler,
    complete: Handler,
    profile: Profile,
    receipt: Handler,
}

/// The one registration line of a solo game in [`crate::games::SOLO`].
pub const fn register<G: SoloGame>() -> Registration {
    Registration {
        id: G::ID,
        keep: G::KEEP,
        fair_draw: G::FAIR_DRAW,
        follow_up: G::FOLLOW_UP,
        record: G::record,
        play: |state, user, body| Box::pin(engine::play::<G>(state, user, body)),
        complete: |state, user, body| Box::pin(engine::complete::<G>(state, user, body)),
        profile: |state, user| Box::pin(engine::profile::<G>(state, user)),
        receipt: |state, user, body| Box::pin(engine::receipt::<G>(state, user, body)),
    }
}

/// The registered game whose ledger slug is `slug`, and how it keeps receipts.
pub(crate) fn kept(slug: &str) -> Option<(&'static str, Keep)> {
    crate::games::solo_game(slug).map(|game| (game.id, game.keep))
}

/// Where a play's follow-up credit (2048 reward) is kept beside its entry.
pub(crate) fn follow_up_id(entry: Uuid) -> Uuid {
    Uuid::new_v5(&entry, b"reward")
}

#[derive(Deserialize)]
pub struct GamePath {
    game: String,
}

fn game(path: &str) -> Option<&'static Registration> {
    crate::games::solo_game(path)
}

pub async fn play(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
    body: Bytes,
) -> Response {
    match game(&id) {
        Some(game) => (game.play)(state, user.user_id, body).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn offer(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
) -> Response {
    match game(&id) {
        Some(game) if game.fair_draw => respond(engine::offer(&state.pool, user.user_id, game.id)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn complete(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
    body: Bytes,
) -> Response {
    match game(&id) {
        Some(game) => (game.complete)(state, user.user_id, body).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn profile(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
) -> Response {
    match game(&id) {
        Some(game) => (game.profile)(state, user.user_id).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn history(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
    Query(query): Query<history::HistoryQuery>,
) -> Response {
    match game(&id) {
        Some(game) => respond(history::page(&state.pool, user.user_id, game, query).await),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn receipt(
    State(state): State<AppState>,
    user: AuthUser,
    Path(GamePath { game: id }): Path<GamePath>,
    body: Bytes,
) -> Response {
    match game(&id) {
        Some(game) => (game.receipt)(state, user.user_id, body).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn respond(result: Result<Value, Refusal>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(refusal) => refusal.response(),
    }
}
