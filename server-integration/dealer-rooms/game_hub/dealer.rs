//! The dealer-room family (百家乐, 押大小, 鱼虾蟹): betting rounds against the
//! house on a [`super::Hub`] room actor, beside [`super::cards::CardTable`]
//! and [`super::board::BoardTable`].
//!
//! A game implements [`DealerRoom`] (its wagers, draw, settlement receipt and
//! views) and registers with one `dealer <module>::<type>;` line in
//! `games::register!`. Everything else is this table's:
//!
//! * One actor and one deadline per room. A wager is an in-memory change and
//!   one small typed `wager` event: the same public frame to every socket,
//!   plus the bettor's own fields to the bettor. Full state frames go out only
//!   at boundaries (a seat change, a settled or newly opened round).
//! * A 金豆 wager reserves the stake in the bean authority in memory
//!   ([`crate::bean_ledger::reserve`], the card-room reservation every hub bean
//!   room uses); nothing waits on the database. The open stakes ride in the
//!   checkpoint's `bean_match.balances`, so a committed boundary checkpoint
//!   never releases a live wager.
//! * Persistence is write-behind and only at boundaries: the settled round's
//!   ledger postings and records commit in the same transaction as its
//!   checkpoint ([`crate::game_checkpoint::Settlement::Dealer`]), and its
//!   wallet effects are projected exactly like a hub card hand's.
//! * A crash abandons the open round, as for every hub hand: recovery opens a
//!   fresh round and its wagers (memory-only reservations, never a debit) are
//!   gone. A release handoff instead carries the round over intact.
//!
//! Bets, buy-ins, standings and social items all travel on the room
//! socket; the room's HTTP surface is the hub's create / leave / dissolve plus
//! the game profile and bean history.

pub(crate) use super::dealer_round::DealerHistory;
use super::dealer_round::{record_practice, settle_plays};
pub use super::dealer_round::{DealerBet, RoundState, SettledRound, WalletUnit, POINTS_STACK};
use super::dealer_tip::{self, Dealer, DealerTip};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::Instant;
use uuid::Uuid;

use super::seats::{admit_socket, Conns, HubSeat, SeatKind, SeatRow};
use super::standings::Finish;
use super::{spectators, Checkpoint, Cmd, GameRoom, Hub, RoomError, Spectators};
use crate::app_state::AppState;
use crate::auth::middleware::AuthUser;
use crate::db_writer::{PgConnection, PgPool};
use crate::room_clock::{now_ms, RoomClock};

pub type DealerState<R> =
    RoundState<<R as DealerRoom>::Wager, <R as DealerRoom>::Outcome, <R as DealerRoom>::Extra>;
/// A settled round of game `R`.
pub type DealerRound<R> =
    SettledRound<<R as DealerRoom>::Wager, <R as DealerRoom>::Outcome, <R as DealerRoom>::Proof>;

/// A state frame a full socket queue skipped is sent again this much later.
const RESYNC_MS: i64 = 1_000;

/// One dealer-room game: its wager, draw, settlement receipt and view fields
/// over the shared [`RoundState`]. Everything else — the actor, the wager
/// pipeline, bots, bean reservation, settlement persistence, frames and
/// events — is [`DealerTable`]'s.
pub trait DealerRoom: Send + Sync + Sized + 'static {
    /// Registry id: checkpoint key, `/ws/<id>` segment and bean-receipt game.
    const GAME: &'static str;
    /// `game_catalog` code the round records are keyed by.
    const CATALOG: i16;
    /// An optional history projection for receipts that refer to round evidence.
    const RECORD_DETAIL: Option<&'static str> = None;
    /// Seats per room, humans and AI co-bettors together.
    const MAX_MEMBERS: usize;
    /// The smallest wager: a gold-bean room seats only a player whose
    /// available beans cover it.
    const MIN_STAKE: i64;
    /// The game's wager limit before any room denomination limit.
    const MAX_STAKE: i64;
    /// Admission limit for new gold-bean wagers.
    const BEAN_MAX_STAKE: i64 = Self::MAX_STAKE;
    /// Betting closes this long before the draw.
    const BET_LOCK_MS: i64;
    const SOLO_PRACTICE: bool = false;
    const SHOW_MEMBER_WAGERS: bool = true;
    /// Dice rooms can close on the last wager even when the deadline has
    /// just passed. Baccarat leaves an overdue round to its scheduled tick.
    const CLOSE_ALL_BETS_AFTER_DEADLINE: bool = true;
    /// Games with a fixed draw schedule wait out their full betting window.
    const CLOSE_WHEN_ALL_BET: bool = true;
    /// A deadline bound to a published commitment cannot shift on handoff.
    const FIXED_BET_DEADLINE: bool = false;
    /// Keep the round's evidence and its outcome in one durable boundary.
    const DURABLE_ROUND: bool = false;
    /// Each wager carries the bettor's browser seed, folded into the draw
    /// ([`RoundState::player_seeds`]).
    const PLAYER_SEEDS: bool = false;
    /// Top-level fields that belong to the viewer's own seat (wallet, own
    /// wager, own result). A spectator frame nulls them.
    const PRIVATE_FIELDS: &'static [&'static str];
    /// The member-row (and own-frame) field holding a wager.
    const WAGER_FIELD: &'static str;
    type Wager: Clone + PartialEq + Serialize + DeserializeOwned + Send + Sync + 'static;
    type Outcome: Clone + Serialize + DeserializeOwned + Send + Sync + 'static;
    type Extra: Clone + Serialize + DeserializeOwned + Send + Sync + 'static;
    /// What a settled round keeps beside the shared [`SettledRound`] fields
    /// for its receipts (the draw proof, jackpots).
    type Proof: Send + Sync + 'static;

    fn hub() -> &'static Hub<DealerTable<Self>>;
    /// Creation options stay fixed for the room’s life.
    fn new_state(now: i64, bots: usize, opts: &DealerOptions) -> DealerState<Self>;
    /// Opens the next round with a fresh draw: after a shown result
    /// ([`Self::advance`]), or discarding the open round's wagers.
    fn reopen(state: &mut DealerState<Self>, now: i64);
    /// The process restarted without a release handoff. A result is shown as
    /// soon as its checkpoint is queued, so the crashed process may have
    /// revealed a draw the durable state still holds open: the open round is
    /// abandoned for a fresh one (its wagers were reservations, never a
    /// debit). A game whose draws come from durable state (a shoe) discards
    /// that too.
    fn restart(state: &mut DealerState<Self>, now: i64) {
        if state.result.is_none() {
            Self::reopen(state, now);
        }
    }
    fn restore(state: &mut DealerState<Self>, now: i64, planned: bool) {
        if !planned {
            Self::restart(state, now);
        }
    }
    /// A wager's evidence is written in the same transaction as its checkpoint.
    fn wager_evidence(
        _state: &mut DealerState<Self>,
        _uid: Uuid,
        _now: i64,
    ) -> Result<Option<crate::game_checkpoint::Settlement>, String> {
        Ok(None)
    }
    fn wager_ack(_state: &DealerState<Self>, _uid: Uuid, _body: &mut Value) {}
    fn void_evidence(
        _state: &DealerState<Self>,
        _reason: &'static str,
        _now: i64,
    ) -> Result<Option<crate::game_checkpoint::Settlement>, String> {
        Ok(None)
    }
    /// The whole stake of a wager within the game's limits; `None` refuses it
    /// as `invalid_bet`.
    fn valid_stake(wager: &Self::Wager) -> Option<i64>;
    fn permits_wager(_state: &DealerState<Self>, _wager: &Self::Wager) -> bool {
        true
    }
    fn max_stake(unit: WalletUnit) -> i64 {
        match unit {
            WalletUnit::Beans => Self::BEAN_MAX_STAKE,
            WalletUnit::Practice => Self::MAX_STAKE,
        }
    }
    /// The open round's draw commitment, for games with a committed draw: a
    /// wager must name it.
    fn commitment(_state: &DealerState<Self>) -> Option<&str> {
        None
    }
    /// Pre-bet shoe preparation is idle until a seated browser can contribute.
    fn awaiting_shuffle_seed(_state: &DealerState<Self>) -> bool {
        false
    }
    /// Accept the first contribution per seated user for this commitment.
    /// An identical retry returns false and needs no checkpoint.
    fn shuffle_seed(
        _state: &mut DealerState<Self>,
        _uid: Uuid,
        _commitment: &str,
        _seed: String,
        _now: i64,
    ) -> Result<bool, &'static str> {
        Err("invalid_action")
    }
    /// A newly announced draw must survive the actor and its current process.
    const DURABLE_DRAW_PREPARATION: bool = false;
    /// Prepare a due draw. A pending external input leaves the same round open
    /// for a later attempt, with further wagers already closed by its deadline.
    fn ready_to_settle(
        _pool: &PgPool,
        _code: &str,
        _state: &mut DealerState<Self>,
        _now: i64,
        _checkpoint: &mut Checkpoint,
    ) -> impl Future<Output = bool> + Send {
        async { true }
    }
    /// Settles a due round in memory: `None` when nothing was due.
    fn settle(state: &mut DealerState<Self>, now: i64) -> Option<DealerRound<Self>>;
    /// Bean bonuses [`Self::credit_bonuses`] credits beside the deltas.
    fn bonus_credits(_round: &DealerRound<Self>) -> Vec<(Uuid, i64)> {
        Vec::new()
    }
    /// Credits [`Self::bonus_credits`] in the settlement transaction, after
    /// the round's play receipts.
    fn credit_bonuses(
        conn: &mut PgConnection,
        code: &str,
        round: &DealerRound<Self>,
    ) -> impl Future<Output = sqlx::Result<()>> + Send {
        let _ = (conn, code, round);
        async { Ok(()) }
    }
    /// Writes evidence in the same transaction as the settlement and checkpoint.
    fn persist_round_evidence(
        _conn: &mut PgConnection,
        _round: &DealerRound<Self>,
    ) -> impl Future<Output = sqlx::Result<()>> + Send {
        async { Ok(()) }
    }
    /// The settled round's own receipt fields (its draw), an object shared by
    /// every bettor's record.
    fn round_receipt(round: &DealerRound<Self>) -> Value;
    /// One bettor's receipt fields (wager, payout proof), an object.
    fn bettor_receipt(
        round: &DealerRound<Self>,
        user: Uuid,
        wager: &Self::Wager,
        delta: i64,
    ) -> Value;
    /// Fields shared by all viewers at this instant, except the road and the
    /// member rows.
    fn public_fields(code: &str, state: &DealerState<Self>, now: i64) -> Value;
    /// The settled result as one viewer sees it; `settled` is the viewer's
    /// own wager and delta (a draw game asserts them in its payout proof).
    fn shown_result(
        _state: &DealerState<Self>,
        result: &Self::Outcome,
        _settled: Option<(&Self::Wager, i64)>,
    ) -> Value {
        json!(result)
    }
    /// Further fields of the viewer's own seat (a jackpot won).
    fn viewer_extra(_state: &DealerState<Self>, _uid: Uuid, _out: &mut Value) {}
    /// Players can tip the croupier ([`super::dealer_tip`]).
    const TIPS: bool = false;
    /// A paid tip: `dealer` keeps `uid` company.
    fn keep_company(_state: &mut DealerState<Self>, _uid: Uuid, _dealer: Dealer) {}

    /// The whole stake a held wager keeps open.
    fn stake(wager: &Self::Wager) -> i64 {
        Self::valid_stake(wager).unwrap_or(0)
    }
    /// Stands one AI co-bettor up (removes it and any wager it holds this
    /// round; bots have no wallet). `false`: no such bot.
    fn remove_bot(state: &mut DealerState<Self>, bot: Uuid) -> bool {
        let before = state.bots.len();
        state.bots.retain(|b| b.id != bot);
        state.bot_bets.remove(&bot);
        state.bot_deltas.remove(&bot);
        state.bots.len() != before
    }
    /// The wager AI co-bettor `bot` shows at `now` (`None` until it "places" it).
    fn bot_wager(state: &DealerState<Self>, bot: Uuid, now: i64) -> Option<Value> {
        state
            .bot_bets
            .get(&bot)
            .filter(|bet| state.result.is_some() || bet.at_ms <= now)
            .map(|bet| json!(bet.wager))
    }
    /// The first instant after `after` at which a hidden bot wager shows.
    fn next_reveal_ms(state: &DealerState<Self>, after: i64) -> Option<i64> {
        if state.result.is_some() {
            return None;
        }
        state
            .bot_bets
            .values()
            .map(|bet| bet.at_ms)
            .filter(|at| *at > after)
            .min()
    }
    /// Moves the round's clocks past a release freeze of `elapsed_ms`.
    fn shift_release_clocks(state: &mut DealerState<Self>, elapsed_ms: i64) {
        if !Self::FIXED_BET_DEADLINE || state.result.is_some() {
            state.deadline_ms = state.deadline_ms.saturating_add(elapsed_ms);
            for bet in state.bot_bets.values_mut() {
                bet.at_ms = bet.at_ms.saturating_add(elapsed_ms);
            }
        }
        state.clock.expires_at_ms = state
            .clock
            .expires_at_ms
            .map(|at| at.saturating_add(elapsed_ms));
    }
    /// Opens the next round once the result has been shown; true if it did.
    fn advance(state: &mut DealerState<Self>, now: i64) -> bool {
        if state.result.is_some() && now >= state.deadline_ms {
            Self::reopen(state, now);
            return true;
        }
        false
    }
}

/// A wager the round accepts, checked against everything but the bettor's
/// balance. `wager: None` cancels.
struct Admitted<W> {
    wager: Option<W>,
    stake: i64,
    seed: Option<String>,
}

/// Checks a `place` request against the open round. `Ok(None)` is an exact
/// retry (same wager, and same seed where seeds count), read-only even after
/// betting closed or the round settled.
fn admit_bet<R: DealerRoom>(
    state: &DealerState<R>,
    uid: Uuid,
    req: DealerBet<R::Wager>,
    now: i64,
) -> Result<Option<Admitted<R::Wager>>, &'static str> {
    if state.round_id != req.round_id {
        return Err("bet_closed");
    }
    let commitment = R::commitment(state);
    if req
        .commitment
        .as_deref()
        .is_some_and(|seen| commitment.is_some_and(|current| current != seen))
    {
        return Err("fairness_conflict");
    }
    if state.bets.get(&uid) == req.bet.as_ref()
        && (req.bet.is_none()
            || !R::PLAYER_SEEDS
            || state.player_seeds.get(&uid).map(String::as_str) == req.client_seed.as_deref())
    {
        return Ok(None);
    }
    if !state.betting_open(now, R::BET_LOCK_MS) {
        return Err("bet_closed");
    }
    // A departed bettor's wager stays in the round and a newcomer may take the
    // seat, so the round's bettors are capped by the table, not the seats:
    // a draw folds in at most one seed per seat.
    if req.bet.is_some() && !state.bets.contains_key(&uid) && state.bets.len() >= R::MAX_MEMBERS {
        return Err("room_full");
    }
    let mut seed = None;
    let stake = match &req.bet {
        None => 0,
        Some(wager) => {
            if !R::permits_wager(state, wager) {
                return Err("invalid_bet");
            }
            let stake = R::valid_stake(wager)
                .filter(|stake| (1..=R::max_stake(state.wallet_unit)).contains(stake))
                .ok_or("invalid_bet")?;
            if commitment.is_some() && req.commitment.as_deref() != commitment {
                return Err("fairness_required");
            }
            if R::PLAYER_SEEDS {
                let candidate = req
                    .client_seed
                    .filter(|seed| draw_games::proof::seed_bytes(seed).is_ok())
                    .ok_or("fairness_required")?;
                if state
                    .player_seeds
                    .iter()
                    .any(|(user, existing)| *user != uid && *existing == candidate)
                {
                    return Err("fairness_required");
                }
                seed = Some(candidate);
            }
            stake
        }
    };
    if req.bet_revision != state.bet_revisions.get(&uid).copied().unwrap_or(0) {
        return Err("bet_changed");
    }
    Ok(Some(Admitted {
        wager: req.bet,
        stake,
        seed,
    }))
}

/// Replaces the bettor's whole wager with an admitted one.
fn apply_bet<R: DealerRoom>(state: &mut DealerState<R>, uid: Uuid, admitted: Admitted<R::Wager>) {
    match admitted.wager {
        Some(wager) => {
            state.bets.insert(uid, wager);
            if let Some(seed) = admitted.seed {
                state.player_seeds.insert(uid, seed);
            }
        }
        None => {
            state.bets.remove(&uid);
            state.player_seeds.remove(&uid);
        }
    }
    *state.bet_revisions.entry(uid).or_default() += 1;
}

/// Writes a settled round inside its checkpoint transaction: a 金豆 round as
/// one [`crate::bean_ledger`] posting (then the game's bonus credits and the
/// bettors' records), a points round as one practice record per bettor.
/// Bettors whose account has since been deleted are skipped.
async fn persist_round<R: DealerRoom>(
    conn: &mut PgConnection,
    code: &str,
    round: &DealerRound<R>,
) -> sqlx::Result<()> {
    use crate::bean_ledger::{Entry, Kind, Posting};
    R::persist_round_evidence(&mut *conn, round).await?;
    if round.bettors.is_empty() {
        return Ok(());
    }
    let fields = |value: Value| match value {
        Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    };
    let mut shared = fields(R::round_receipt(round));
    shared.insert("room_code".into(), json!(code));
    shared.insert("round_no".into(), json!(round.round_no));
    if !round.beans {
        let rows = round
            .bettors
            .iter()
            .map(|(user, wager, delta)| {
                let mut row = shared.clone();
                row.extend(fields(R::bettor_receipt(round, *user, wager, *delta)));
                row.insert("unit".into(), json!("practice"));
                (*user, *delta, Value::Object(row))
            })
            .collect();
        return record_practice(
            conn,
            R::CATALOG,
            round.round_id,
            round.session_id,
            round.has_bots,
            rows,
        )
        .await;
    }
    shared.insert("request_id".into(), json!(round.round_id));
    let plays = Posting {
        game: R::GAME,
        kind: Kind::Round,
        record_id: round.round_id,
        room_code: Some(code),
        session: Some(round.session_id),
        has_bots: round.has_bots,
        meta: Value::Object(shared),
        entries: round
            .bettors
            .iter()
            .map(|(user, wager, delta)| Entry {
                user: *user,
                delta: *delta,
                completes_hand: true,
                won: *delta > 0,
                meta: Some(R::bettor_receipt(round, *user, wager, *delta)),
            })
            .collect(),
    };
    let Some(records) = settle_plays(&mut *conn, &plays).await? else {
        return Ok(());
    };
    R::credit_bonuses(&mut *conn, code, round).await?;
    crate::game_records::record_details(
        &mut *conn,
        R::CATALOG,
        round.round_id,
        Some(round.session_id),
        round.has_bots,
        false,
        &records,
    )
    .await
}

/// A payout proof that also asserts the settlement the viewer was shown, so
/// verification detects a mismatch between that settlement and the rules.
pub(crate) fn settled_proof(mut proof: Value, delta: i64) -> Value {
    proof["delta"] = json!(delta);
    proof["won"] = json!(delta > 0);
    proof
}

/// Writes the viewer's own wager and shown result into `out` and returns
/// the stake the viewer holds open.
fn viewer_fields<R: DealerRoom>(state: &DealerState<R>, uid: Uuid, out: &mut Value) -> i64 {
    let bet = state.bets.get(&uid);
    out[R::WAGER_FIELD] = json!(bet);
    out["result"] = state.result.as_ref().map_or(Value::Null, |result| {
        R::shown_result(state, result, bet.zip(state.deltas.get(&uid).copied()))
    });
    R::viewer_extra(state, uid, out);
    if state.result.is_none() {
        bet.map_or(0, R::stake)
    } else {
        0
    }
}

/// Everyone at the table with their shown wager, humans first, then AI
/// co-bettors (whose wager shows once they have "placed" it). `interaction_key`
/// addresses a row for thrown items.
fn member_rows<R: DealerRoom>(
    state: &DealerState<R>,
    members: &[(Uuid, &str)],
    now: i64,
) -> Vec<Value> {
    let settled = state.result.is_some();
    let humans = members.iter().map(|(id, name)| {
        let mut row = json!({"name":name,"user_id":id,"me":false,"ai":false,
            "interaction_key":format!("user:{id}"),
            "delta":if settled && R::SHOW_MEMBER_WAGERS {state.deltas.get(id).copied()} else {None}});
        row[R::WAGER_FIELD] = json!(R::SHOW_MEMBER_WAGERS.then(|| state.bets.get(id)).flatten());
        row
    });
    let bots = state.bots.iter().enumerate().map(|(i, bot)| {
        let mut row = json!({"name":bot.name,"user_id":null,"bot_id":bot.id,"me":false,"ai":true,
            "chips":bot.chips,"interaction_key":format!("bot:{i}"),
            "delta":if settled {state.bot_deltas.get(&bot.id).copied()} else {None}});
        row[R::WAGER_FIELD] = json!(R::bot_wager(state, bot.id, now));
        row
    });
    humans.chain(bots).collect()
}

/// A settled dealer round riding its checkpoint
/// ([`crate::game_checkpoint::Settlement::Dealer`]).
pub trait DealerSettlement: Send + Sync {
    /// A paid result, distinct from an acceptance or void in the same queue.
    fn settled_round_id(&self) -> Option<Uuid>;
    /// Accounts the settlement transaction locks.
    fn participants(&self) -> Vec<Uuid>;
    /// A 金豆 round's wallet effects, projected like a card hand's.
    fn bean_hand(&self) -> Option<&crate::card_settlement::HandRecord>;
    /// Accounts credited beside their play receipt (a jackpot): their memory
    /// wallet reloads once the round is durable.
    fn bonus_users(&self) -> Vec<Uuid>;
    fn persist<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        code: &'a str,
    ) -> BoxFuture<'a, sqlx::Result<()>>;
}

struct Settled<R: DealerRoom> {
    round: DealerRound<R>,
    hand: Option<crate::card_settlement::HandRecord>,
}

impl<R: DealerRoom> DealerSettlement for Settled<R> {
    fn settled_round_id(&self) -> Option<Uuid> {
        Some(self.round.round_id)
    }
    fn participants(&self) -> Vec<Uuid> {
        self.round.bettors.iter().map(|(u, _, _)| *u).collect()
    }
    fn bean_hand(&self) -> Option<&crate::card_settlement::HandRecord> {
        self.hand.as_ref()
    }
    fn bonus_users(&self) -> Vec<Uuid> {
        R::bonus_credits(&self.round)
            .into_iter()
            .map(|(u, _)| u)
            .collect()
    }
    fn persist<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        code: &'a str,
    ) -> BoxFuture<'a, sqlx::Result<()>> {
        Box::pin(persist_round::<R>(conn, code, &self.round))
    }
}

/// What the host chooses on `POST /api/games/<game>/rooms`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DealerOptions {
    /// AI co-bettors seated with the host (人机).
    #[serde(default)]
    pub bots: u8,
    /// Session length; omitted means one hour (`crate::room_clock`).
    #[serde(default)]
    pub duration_secs: Option<u32>,
    /// 金豆 room; omitted means a 积分 (points) room.
    #[serde(default)]
    pub beans: bool,
    /// A private one-seat practice table, including for guests.
    #[serde(default)]
    pub solo: bool,
    /// Baccarat pair side bets. Omitted means enabled at a Baccarat table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_bets: Option<bool>,
    /// A public 金豆 table of the 大厅 ([`super::public_tables`]): strangers
    /// are seated by the lobby. Never accepted from the create API.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_matchmaking: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DealerSeat {
    pub(crate) kind: SeatKind,
    pub(crate) name: String,
    /// The AI co-bettor this seat shows (`RoundState::bots`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) bot: Option<Uuid>,
    #[serde(skip)]
    pub(crate) conns: Conns,
    #[serde(skip)]
    pub(crate) absent_since: Option<Instant>,
    #[serde(skip)]
    pub(crate) leaving: bool,
}
crate::hub_seat!(DealerSeat);

impl DealerSeat {
    fn human(user: Uuid, name: String) -> Self {
        Self {
            kind: SeatKind::Human(user),
            name,
            bot: None,
            conns: Conns::new(),
            absent_since: Some(Instant::now()),
            leaving: false,
        }
    }
}

/// The checkpoint: the room, its seats and the round (flattened). The bean
/// reservation view (`bean_match`) is added by [`DealerTable::checkpoint_state`].
#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
struct Saved<R: DealerRoom> {
    version: u8,
    code: String,
    host: Uuid,
    opts: DealerOptions,
    seats: Vec<Option<DealerSeat>>,
    #[serde(flatten)]
    round: DealerState<R>,
}

/// What a seated socket sends.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", bound = "B: DeserializeOwned")]
pub enum DealerMsg<B> {
    Ping,
    /// A full state frame again (the page returned from the background).
    Sync,
    ShuffleSeed {
        id: u64,
        #[serde(flatten)]
        body: crate::protocol::ShuffleSeed,
    },
    /// This round's whole wager; answered by `wager_ack`.
    Place {
        id: u64,
        body: B,
    },
    /// A points room's top-up.
    BuyIn {
        id: u64,
        units: i64,
        revision: i64,
    },
    /// The only person at the table stands an AI co-bettor up.
    RemoveBot {
        id: u64,
        bot_id: Uuid,
    },
    /// Tips the croupier on this player's screen; `request` is paid once.
    Tip {
        id: u64,
        request: Uuid,
        dealer: Dealer,
    },
    Standings {
        id: u64,
        #[serde(default)]
        limit: Option<i64>,
        #[serde(default)]
        offset: Option<i64>,
    },
    ThrowItem {
        revision: i64,
        target_seat: usize,
        target_key: String,
        item: crate::protocol::ThrowItem,
    },
}

/// Work a room started off its actor, reporting back.
pub enum DealerDone {
    Wager(DealerPersistedWager),
    Tip(DealerTip),
}

/// Completion of the durable signed evidence for one accepted wager.
pub struct DealerPersistedWager {
    user: Uuid,
    round: Uuid,
    bet_revision: u64,
    result: Result<(), String>,
}

pub struct DealerTable<R: DealerRoom> {
    reminders: super::chat::ChatRoom,
    cp: Checkpoint,
    pool: PgPool,
    saved: Saved<R>,
    closing: bool,
    spectators: Spectators,
    human_activity: bool,
    /// Each latest wager whose signed evidence is still in the writer.
    pending_acceptances: HashMap<Uuid, u64>,
    /// Players whose tip is being charged.
    tipping: HashSet<Uuid>,
    /// Each bettor's last shown bean balance ([`Self::balance`]).
    wallets: HashMap<Uuid, i64>,
    /// Bots whose wager this round already went out.
    shown_bots: HashSet<Uuid>,
    /// A full state frame is owed after a full socket queue.
    resync_at: Option<i64>,
    /// A due deadline that could not act retries no sooner than this.
    retry_at: i64,
    _game: PhantomData<fn() -> R>,
}

/// The frozen single-viewer projection a room socket receives: the shared,
/// immutable road beside this viewer's fields (`ws_codec` diffs only the
/// fields and appends a new road row).
#[derive(Serialize)]
pub(crate) struct DealerFrame {
    #[serde(flatten)]
    pub(crate) fields: Value,
    #[serde(serialize_with = "DealerFrame::serialize_history")]
    pub(crate) history: Arc<DealerHistory>,
}

impl DealerFrame {
    fn serialize_history<S: serde::Serializer>(
        history: &DealerHistory,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        history.raw().serialize(s)
    }
}

/// The road, roster and shown wagers are common to every viewer of one
/// publication; only the chosen seat's fields change before each frame.
struct DealerView {
    body: Value,
    seats: Vec<Uuid>,
    marked: Option<usize>,
}

impl DealerView {
    fn new<R: DealerRoom>(
        code: &str,
        state: &DealerState<R>,
        members: &[(Uuid, &str)],
        now: i64,
        watching: usize,
    ) -> Self {
        let mut body = R::public_fields(code, state, now);
        body["members"] = Value::Array(member_rows::<R>(state, members, now));
        body["revision"] = json!(state.revision);
        body["room_clock"] = state.clock.view(now);
        body["spectators"] = json!(watching);
        Self {
            body,
            seats: members.iter().map(|(id, _)| *id).collect(),
            marked: None,
        }
    }

    fn frame<R: DealerRoom>(&self, state: &DealerState<R>) -> DealerFrame {
        DealerFrame {
            fields: self.body.clone(),
            history: state.history.clone(),
        }
    }

    /// `backing`: what the wallet can stake at this room after every other
    /// table's hold (see [`DealerTable::backing`]).
    fn seat<R: DealerRoom>(
        &mut self,
        state: &DealerState<R>,
        uid: Uuid,
        (balance, backing): (i64, i64),
    ) {
        if let Some(fields) = self.body.as_object_mut() {
            fields.remove("you");
            fields.remove("spectator");
        }
        let stake = viewer_fields::<R>(state, uid, &mut self.body);
        self.body["balance"] = json!(balance);
        self.body["available"] = json!((backing - stake).max(0));
        self.body["bet_revision"] = json!(state.bet_revisions.get(&uid).copied().unwrap_or(0));
        self.body["delta"] = json!(state.deltas.get(&uid));
        if let Some(last) = self.marked.take() {
            self.body["members"][last]["me"] = json!(false);
        }
        self.marked = self.seats.iter().position(|id| id == &uid);
        if let Some(seat) = self.marked {
            self.body["members"][seat]["me"] = json!(true);
            self.body["throws"] = state.throws.state(uid, seat, state.round_id.to_string());
        } else if let Some(fields) = self.body.as_object_mut() {
            fields.remove("throws");
        }
    }

    fn spectator<R: DealerRoom>(&mut self, state: &DealerState<R>, watching: usize) {
        // The draw proof is public; payout proofs and wallets belong to one seat.
        self.seat::<R>(state, Uuid::nil(), (0, 0));
        for field in R::PRIVATE_FIELDS {
            self.body[*field] = Value::Null;
        }
        self.body["throws"] = Value::Null;
        spectators::mark(&mut self.body, watching);
    }
}

impl<R: DealerRoom> DealerTable<R> {
    fn beans(&self) -> bool {
        self.saved.round.wallet_unit.beans()
    }

    fn state(&self) -> &DealerState<R> {
        &self.saved.round
    }

    fn checkpoint_bean_match(&self) -> Value {
        // The bean authority reserves open stakes only.
        let balances: BTreeMap<_, _> = if self.beans() && self.state().result.is_none() {
            self.state()
                .bets
                .iter()
                .map(|(uid, wager)| (uid.to_string(), R::stake(wager).max(0)))
                .collect()
        } else {
            BTreeMap::new()
        };
        json!({"enabled": self.beans(), "balances": balances})
    }

    fn frozen_wager_checkpoint(&self) -> (Value, Arc<crate::game_checkpoint::FrozenFields>) {
        let saved = Saved::<R> {
            version: self.saved.version,
            code: self.saved.code.clone(),
            host: self.saved.host,
            opts: self.saved.opts,
            // Socket senders belong to the live seats. Their persisted fields
            // are already serialized in the admission metadata below.
            seats: Vec::new(),
            round: self.saved.round.clone(),
        };
        // Keep the stake projection available for admission. The frozen round
        // shares immutable history until the ordered writer serializes it.
        let state = json!({
            "opts": { "beans": saved.opts.beans },
            "seats": self.saved.seats,
            "bean_match": self.checkpoint_bean_match(),
        });
        let fields = crate::game_checkpoint::FrozenFields::new(move |state| {
            let seats = state["seats"].take();
            let bean_match = state["bean_match"].take();
            *state = serde_json::to_value(&saved).expect("dealer checkpoint");
            state["seats"] = seats;
            state["bean_match"] = bean_match;
        });
        (state, fields)
    }

    /// Seated humans in seat order, with their names.
    fn humans(&self) -> Vec<(Uuid, &str)> {
        self.saved
            .seats
            .iter()
            .flatten()
            .filter_map(|s| s.user_id().map(|u| (u, s.name.as_str())))
            .collect()
    }

    /// The interaction keys of the member rows, in view order.
    fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .humans()
            .into_iter()
            .map(|(u, _)| format!("user:{u}"))
            .collect();
        keys.extend((0..self.state().bots.len()).map(|i| format!("bot:{i}")));
        keys
    }

    /// What the player can stake from: the room's own stack in a points room,
    /// the bean wallet (with this room's results already in it) otherwise.
    /// While a wallet reloads (after a jackpot credit) its last shown balance
    /// stands in.
    /// The wallet balance, and what it can stake at this room: in a 金豆 room
    /// the balance less every other table's hold (a squid hand still running
    /// at a hold'em table the player just left, a card room's stack), the
    /// same ceiling `fund` reserves against. Falls back to the balance while
    /// that projection cannot answer; `fund` still refuses an unbacked stake.
    fn wallet(&mut self, uid: Uuid) -> (i64, i64) {
        let balance = self.balance(uid);
        if !self.beans() {
            return (balance, balance);
        }
        let backing = crate::beans_read_memory::card_stack_backing(
            &self.pool,
            R::GAME,
            &self.saved.code,
            uid,
        )
        .map_or(balance, |(funded, _)| {
            i64::try_from(funded).unwrap_or(balance).min(balance)
        });
        (balance, backing)
    }

    fn balance(&mut self, uid: Uuid) -> i64 {
        if !self.beans() {
            return self.state().stack(uid);
        }
        match crate::beans_read_memory::ensure(&self.pool, uid) {
            Ok(wallet) => *self.wallets.entry(uid).insert_entry(wallet.balance).get(),
            Err(_) => self.wallets.get(&uid).copied().unwrap_or(0),
        }
    }

    /// Someone in a seat has a live socket: the table keeps dealing.
    fn watched_by_seat(&self) -> bool {
        self.saved
            .seats
            .iter()
            .flatten()
            .any(|s| s.user_id().is_some() && !s.conns.is_empty())
    }

    fn spectator_view(&self) -> Value {
        let now = now_ms();
        let humans = self.humans();
        let watching = self.spectators.count();
        let mut view = DealerView::new::<R>(&self.saved.code, self.state(), &humans, now, watching);
        view.spectator::<R>(self.state(), watching);
        view.body["history"] = Value::Array(self.state().history.shown());
        view.body
    }

    /// Every seat its own frame and every spectator the shared one.
    fn broadcast(&mut self) {
        self.resync_at = None;
        let now = now_ms();
        let humans: Vec<(Uuid, String)> = self
            .humans()
            .into_iter()
            .map(|(u, n)| (u, n.to_owned()))
            .collect();
        let members: Vec<(Uuid, &str)> = humans.iter().map(|(u, n)| (*u, n.as_str())).collect();
        let watching = self.spectators.count();
        let mut view =
            DealerView::new::<R>(&self.saved.code, self.state(), &members, now, watching);
        if self.saved.opts.solo {
            view.body["solo"] = json!(true);
        }
        let mut skipped = false;
        for (uid, _) in &humans {
            let Some(seat) = self.saved.seats.seat_of(*uid) else {
                continue;
            };
            if self.saved.seats[seat]
                .as_ref()
                .is_none_or(|s| s.conns.is_empty())
            {
                continue;
            }
            let wallet = self.wallet(*uid);
            view.seat::<R>(self.state(), *uid, wallet);
            self.hide_pending_acceptance(*uid, &mut view.body);
            let frame = Arc::new(view.frame::<R>(self.state()));
            for out in self.saved.seats[seat].as_ref().unwrap().conns.values() {
                if let Err(tokio::sync::mpsc::error::TrySendError::Full(())) =
                    out.try_send_dealer(frame.clone())
                {
                    skipped = true;
                }
            }
        }
        if !self.spectators.is_empty() {
            view.spectator::<R>(self.state(), watching);
            let frame = Arc::new(view.frame::<R>(self.state()));
            if self.spectators.send_dealer(&frame) {
                super::announce_spectators(self);
            }
        }
        if skipped {
            self.resync_at = Some(now + RESYNC_MS);
        }
    }

    /// One state frame to one socket (attach, `sync`).
    fn frame_to(&mut self, uid: Uuid, conn: u64) {
        let now = now_ms();
        let humans = self.humans();
        let mut view = DealerView::new::<R>(
            &self.saved.code,
            self.state(),
            &humans,
            now,
            self.spectators.count(),
        );
        if self.saved.opts.solo {
            view.body["solo"] = json!(true);
        }
        let wallet = self.wallet(uid);
        view.seat::<R>(self.state(), uid, wallet);
        self.hide_pending_acceptance(uid, &mut view.body);
        let frame = Arc::new(view.frame::<R>(self.state()));
        if let Some(out) = self
            .saved
            .seats
            .seat_of(uid)
            .and_then(|i| self.saved.seats[i].as_ref())
            .and_then(|s| s.conns.get(&conn))
        {
            if out.try_send_dealer(frame).is_err() {
                self.resync_at = Some(now + RESYNC_MS);
            }
        }
    }

    /// The same text to every seat and spectator; a full seat queue owes that
    /// seat a full frame shortly.
    fn fan_out(&mut self, payload: &str, own: Option<(Uuid, &str)>) {
        let mut skipped = false;
        for seat in self.saved.seats.iter().flatten() {
            let text = match (own, seat.user_id()) {
                (Some((uid, own)), Some(user)) if user == uid => own,
                _ => payload,
            };
            for out in seat.conns.values() {
                if let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) =
                    out.try_send(text.to_owned())
                {
                    skipped = true;
                }
            }
        }
        if self.spectators.send(payload) {
            super::announce_spectators(self);
        }
        if skipped {
            self.resync_at = Some(now_ms() + RESYNC_MS);
        }
    }

    /// The typed event of one accepted human wager: the same public frame to
    /// everyone, the bettor's own wallet fields to the bettor's sockets.
    fn wager_event(&mut self, uid: Uuid) {
        let state = self.state();
        let wager = json!(state.bets.get(&uid));
        let key = format!("user:{uid}");
        let mut event = json!({"t":"wager","round":state.round_id,"revision":state.revision,"field":R::WAGER_FIELD,
            "key":key,"wager":if R::SHOW_MEMBER_WAGERS { wager.clone() } else { Value::Null }});
        let public = event.to_string();
        let stake = state.bets.get(&uid).map_or(0, R::stake);
        let (balance, backing) = self.wallet(uid);
        let state = self.state();
        let mut own = serde_json::Map::new();
        own.insert(R::WAGER_FIELD.into(), wager);
        own.insert(
            "bet_revision".into(),
            json!(state.bet_revisions.get(&uid).copied().unwrap_or(0)),
        );
        own.insert("balance".into(), json!(balance));
        own.insert("available".into(), json!((backing - stake).max(0)));
        event["own"] = Value::Object(own);
        self.wager_acceptance(uid, &mut event["own"]);
        let own = event.to_string();
        self.fan_out(&public, Some((uid, &own)));
    }

    fn hide_pending_acceptance(&self, user: Uuid, body: &mut Value) {
        // A published result has already crossed the ordered settlement barrier.
        if self.state().result.is_none() && self.pending_acceptances.contains_key(&user) {
            body["wager_acceptance"] = Value::Null;
        }
    }

    fn wager_acceptance(&self, user: Uuid, body: &mut Value) {
        if self.pending_acceptances.contains_key(&user) {
            body["wager_acceptance"] = Value::Null;
        } else {
            R::wager_ack(self.state(), user, body);
        }
    }

    fn publish_persisted_wager(&mut self, done: DealerPersistedWager) {
        if done.round != self.state().round_id
            || self.pending_acceptances.get(&done.user) != Some(&done.bet_revision)
        {
            return;
        }
        if let Err(error) = done.result {
            tracing::error!(game = R::GAME, code = %self.saved.code, %error, "dealer_wager_write_failed");
            self.cp.fence();
            return;
        }

        self.pending_acceptances.remove(&done.user);
        let mut event = json!({
            "t": "wager_acceptance",
            "round": done.round,
            "bet_revision": done.bet_revision,
        });
        R::wager_ack(self.state(), done.user, &mut event);
        let Some(seat) = self
            .saved
            .seats
            .seat_of(done.user)
            .and_then(|i| self.saved.seats[i].as_ref())
        else {
            return;
        };
        let text = event.to_string();
        for socket in seat.conns.values() {
            if socket.try_send(text.clone()).is_err() {
                self.resync_at = Some(now_ms() + RESYNC_MS);
            }
        }
    }

    /// Bot wagers whose moment came since the last pass.
    fn reveal_bots(&mut self, now: i64) {
        if self.state().result.is_some() {
            return;
        }
        let shown: Vec<(usize, Value)> = self
            .state()
            .bots
            .iter()
            .enumerate()
            .filter(|(_, bot)| !self.shown_bots.contains(&bot.id))
            .filter_map(|(i, bot)| Some((i, R::bot_wager(self.state(), bot.id, now)?)))
            .collect();
        for (i, wager) in shown {
            let id = self.state().bots[i].id;
            self.shown_bots.insert(id);
            let state = self.state();
            let payload = json!({"t":"wager","round":state.round_id,"revision":state.revision,"field":R::WAGER_FIELD,
                "key":format!("bot:{i}"),"wager":wager})
            .to_string();
            self.fan_out(&payload, None);
        }
    }

    /// Bots already showing at `now` need no event of their own.
    fn mark_shown_bots(&mut self, now: i64) {
        self.shown_bots = self
            .state()
            .bots
            .iter()
            .filter(|bot| R::bot_wager(self.state(), bot.id, now).is_some())
            .map(|bot| bot.id)
            .collect();
    }

    /// A boundary: queue the checkpoint (with a pending settlement, if any)
    /// and send every viewer a full frame.
    async fn boundary(&mut self) -> bool {
        self.boundary_with_durability(false).await
    }

    fn stage_void(&mut self, reason: &'static str, now: i64) -> Result<bool, ()> {
        match R::void_evidence(self.state(), reason, now) {
            Ok(None) => Ok(false),
            Ok(Some(evidence)) => {
                self.cp.pending = Some(evidence);
                Ok(true)
            }
            Err(_) => {
                tracing::error!(game = R::GAME, round_id = %self.state().round_id, reason, "dealer_void_evidence_failed");
                Err(())
            }
        }
    }

    async fn journal_void(&mut self, reason: &'static str, now: i64) -> bool {
        match self.stage_void(reason, now) {
            Ok(false) => true,
            Ok(true) => {
                R::reopen(&mut self.saved.round, now);
                self.pending_acceptances.clear();
                self.saved.round.revision += 1;
                self.save_checkpoint().await
            }
            Err(()) => false,
        }
    }

    async fn boundary_with_durability(&mut self, durable: bool) -> bool {
        if !self
            .saved
            .seats
            .iter()
            .flatten()
            .any(|s| s.user_id().is_some())
            && !self.in_play()
            && self.journal_void("room_closed", now_ms()).await
        {
            self.closing = true;
        }
        let accepted = if durable {
            self.save_checkpoint().await
        } else {
            self.checkpoint_after_action().await
        };
        if accepted {
            self.mark_shown_bots(now_ms());
            self.broadcast();
        }
        accepted
    }

    /// Settles a due round, crediting the room standings, and makes it a
    /// boundary. A round the game cannot settle is voided. `false` when
    /// nothing was due or the boundary was refused.
    async fn settle(&mut self, now: i64) -> bool {
        let due = self.state().result.is_none() && now >= self.state().deadline_ms;
        if due {
            if R::awaiting_shuffle_seed(self.state()) && !self.watched_by_seat() {
                return false;
            }
            let revision = self.state().revision;
            if !R::ready_to_settle(
                &self.pool,
                &self.saved.code,
                &mut self.saved.round,
                now,
                &mut self.cp,
            )
            .await
            {
                if revision != self.state().revision {
                    if R::DURABLE_DRAW_PREPARATION {
                        return self.boundary_with_durability(true).await;
                    }
                    self.broadcast();
                }
                return false;
            }
        }
        let Some(round) = R::settle(&mut self.saved.round, now) else {
            if due {
                // Never retry a round that cannot settle: void it. Its wagers
                // were reservations, released once this checkpoint commits.
                tracing::error!(game = R::GAME, round_id = %self.state().round_id, reason = "invalid_draw", "dealer_round_voided");
                if self.stage_void("invalid_draw", now).is_err() {
                    return false;
                }
                R::reopen(&mut self.saved.round, now);
                self.pending_acceptances.clear();
                self.saved.round.revision += 1;
                let accepted = self.boundary_with_durability(R::DURABLE_ROUND).await;
                if !accepted {
                    // The fresh round is in memory only: owe its frame, and let
                    // its bots' wagers show as they come.
                    self.mark_shown_bots(now);
                    self.resync_at = Some(now + RESYNC_MS);
                }
                return accepted;
            }
            return false;
        };
        let deltas: Vec<(Uuid, i64)> = round.bettors.iter().map(|(u, _, d)| (*u, *d)).collect();
        for (uid, delta) in &deltas {
            let name = self
                .saved
                .seats
                .seat_of(*uid)
                .and_then(|i| self.saved.seats[i].as_ref())
                .map_or_else(
                    || crate::display_name::fallback_display_name(*uid),
                    |s| s.name.clone(),
                );
            self.saved
                .round
                .standings
                .finish(Some(*uid), &name, Finish::from_delta(*delta));
        }
        self.saved.round.revision += 1;
        if deltas.is_empty() && !R::DURABLE_ROUND {
            // Nobody bet: the road moves on with the checkpoint alone.
            return self.boundary().await;
        }
        let hand =
            (self.beans() && !deltas.is_empty()).then(|| crate::card_settlement::HandRecord {
                // A 大厅 public table seats strangers: its rounds are not private-room play.
                private_room: self.private_room(),
                session_id: Some(self.state().history_session_id),
                edition: Uuid::nil(),
                id: round.round_id,
                room_code: self.saved.code.clone(),
                ante: 0,
                pot: 0,
                showdown: true,
                completes_hand: true,
                players: deltas
                    .iter()
                    .enumerate()
                    .map(
                        |(seat, (uid, delta))| crate::card_settlement::HandPlayerRecord {
                            seat,
                            user_id: Some(*uid),
                            name: String::new(),
                            cards: Vec::new(),
                            delta: *delta,
                        },
                    )
                    .collect(),
                log: Value::Null,
                started_at: chrono::Utc::now(),
                deal_reveal: None,
                proof_secret: None,
                shortdeck_bot_loss: None,
            });
        self.cp.pending = Some(crate::game_checkpoint::Settlement::Dealer(Arc::new(
            Settled::<R> { round, hand },
        )));
        self.boundary_with_durability(R::DURABLE_ROUND).await
    }

    /// 所有人下注后立即开骰: once every seated person holds a wager, the round
    /// falls due now instead of waiting out its countdown. It settles on the
    /// room's timer, in its own actor turn: a wager stays an in-memory change
    /// and one event, and the settlement and its checkpoint stay the round's
    /// boundary.
    fn deal_when_all_bet(&mut self, now: i64) {
        let state = self.state();
        if !R::CLOSE_WHEN_ALL_BET
            || self.closing
            || !state.open_bets()
            || (!R::CLOSE_ALL_BETS_AFTER_DEADLINE && now >= state.deadline_ms)
        {
            return;
        }
        let humans = self.humans();
        if humans.is_empty() || !humans.iter().all(|(u, _)| state.bets.contains_key(u)) {
            return;
        }
        self.saved.round.deadline_ms = now;
        // An earlier refused timer pass must not hold the due round back.
        self.retry_at = 0;
    }

    /// Opens the next round once the result has shown and a seat watches.
    async fn advance(&mut self, now: i64) -> bool {
        if self.closing || self.state().clock.expired(now) || !self.watched_by_seat() {
            return false;
        }
        if !R::advance(&mut self.saved.round, now) {
            return false;
        }
        self.pending_acceptances.clear();
        self.saved.round.revision += 1;
        if R::DURABLE_ROUND {
            return self.boundary_with_durability(true).await;
        }
        self.mark_shown_bots(now);
        self.broadcast();
        true
    }

    /// Settles a due round or opens the next one.
    async fn tick(&mut self, now: i64) -> bool {
        if now < self.state().deadline_ms {
            return false;
        }
        if self.state().result.is_none() {
            self.settle(now).await
        } else {
            self.advance(now).await
        }
    }

    fn ack(&self, uid: Uuid, conn: u64, payload: Value) {
        self.saved.seats.send_to(uid, conn, payload.to_string());
    }

    async fn place(&mut self, uid: Uuid, conn: u64, id: u64, bet: DealerBet<R::Wager>) {
        let now = now_ms();
        // A round already due settles first; the wager then meets the next one.
        self.tick(now).await;
        if self.closing {
            return self.ack(
                uid,
                conn,
                json!({"t":"wager_ack","id":id,"error":"room_not_found"}),
            );
        }
        if self.cp.fenced {
            return self.ack(
                uid,
                conn,
                json!({"t":"wager_ack","id":id,"error":"storage_unavailable"}),
            );
        }
        let admitted = match self.fund(uid, admit_bet::<R>(self.state(), uid, bet, now)) {
            Ok(admitted) => admitted,
            Err(code) => return self.ack(uid, conn, json!({"t":"wager_ack","id":id,"error":code})),
        };
        let changed = admitted.is_some();
        if let Some(admitted) = admitted {
            apply_bet::<R>(&mut self.saved.round, uid, admitted);
            self.saved.round.revision += 1;
            let evidence = match R::wager_evidence(&mut self.saved.round, uid, now) {
                Ok(evidence) => evidence,
                Err(error) => {
                    tracing::error!(game = R::GAME, code = %self.saved.code, %error, "dealer_wager_evidence_failed");
                    self.cp.fence();
                    return self.ack(
                        uid,
                        conn,
                        json!({"t":"wager_ack","id":id,"error":"storage_unavailable"}),
                    );
                }
            };
            if let Some(evidence) = evidence {
                self.cp.pending = Some(evidence);
                let timing = crate::performance_measure::stage(
                    crate::performance_measure::Stage::Checkpoint,
                );
                let (state, frozen) = self.frozen_wager_checkpoint();
                let members = self.checkpoint_members();
                let queued = self
                    .cp
                    .after_frozen_action(state, members, Some(frozen))
                    .await;
                drop(timing);
                let Some(durable) = self
                    .cp
                    .writer
                    .as_ref()
                    .filter(|_| queued)
                    .map(|w| w.durable())
                else {
                    self.cp.fence();
                    return self.ack(
                        uid,
                        conn,
                        json!({"t":"wager_ack","id":id,"error":"storage_unavailable"}),
                    );
                };
                let round = self.state().round_id;
                let bet_revision = self.state().bet_revisions[&uid];
                self.pending_acceptances.insert(uid, bet_revision);
                let code = self.saved.code.clone();
                tokio::spawn(async move {
                    let result = durable.await;
                    R::hub()
                        .send(
                            &code,
                            Cmd::Game(DealerDone::Wager(DealerPersistedWager {
                                user: uid,
                                round,
                                bet_revision,
                                result,
                            })),
                        )
                        .await;
                });
            }
            self.human_activity = true;
            self.wager_event(uid);
        }
        let revision = self.state().revision;
        let mut ack = json!({"t":"wager_ack","id":id,"revision":revision});
        self.wager_acceptance(uid, &mut ack);
        self.ack(uid, conn, ack);
        if changed {
            self.deal_when_all_bet(now);
        }
    }

    /// Backs an admitted wager: a points room's own stack covers it, a 金豆
    /// room reserves the whole stake in the bean authority (in memory,
    /// against every other liability) before it is accepted.
    fn fund(
        &self,
        uid: Uuid,
        admitted: Result<Option<Admitted<R::Wager>>, &'static str>,
    ) -> Result<Option<Admitted<R::Wager>>, &'static str> {
        let Some(admitted) = admitted? else {
            return Ok(None);
        };
        if !self.beans() {
            if admitted.stake > self.state().stack(uid) {
                return Err(self.state().wallet_unit.insufficient());
            }
        } else if admitted.stake > 0 {
            crate::bean_ledger::reserve(
                &self.pool,
                crate::bean_ledger::Seat::Room {
                    game: R::GAME,
                    code: &self.saved.code,
                    revision: self.cp.accepted_revision() + 1,
                },
                uid,
                admitted.stake as u64,
            )
            .map_err(|error| match error {
                crate::bean_ledger::ReserveError::Insufficient => "insufficient_beans",
                crate::bean_ledger::ReserveError::Unavailable(_) => "storage_unavailable",
            })?;
        }
        Ok(Some(admitted))
    }

    async fn buy_in(&mut self, uid: Uuid, units: i64, revision: i64) -> Result<(), &'static str> {
        if self.beans() {
            return Err("beans_buy_in_disabled");
        }
        if self.closing || self.state().clock.expired(now_ms()) {
            return Err("room_expired");
        }
        if !(100..=1000).contains(&units) {
            return Err("invalid_options");
        }
        if self.state().revision != revision {
            return Err("stale_revision");
        }
        // Dealer games use ten chips as one base unit, matching their chip increment.
        let after = self
            .state()
            .stack(uid)
            .checked_add(units * 10)
            .filter(|n| *n <= 10_000)
            .ok_or("buy_in_limit")?;
        self.saved.round.stacks.insert(uid, after);
        self.saved.round.revision += 1;
        self.human_activity = true;
        self.boundary().await;
        Ok(())
    }

    /// Starts charging a tip off the actor; [`Self::tipped`] answers it.
    fn tip(
        &mut self,
        uid: Uuid,
        conn: u64,
        id: u64,
        request: Uuid,
        dealer: Dealer,
    ) -> Result<(), &'static str> {
        if !R::TIPS {
            return Err("invalid_options");
        }
        if self.closing || self.state().clock.expired(now_ms()) {
            return Err("room_expired");
        }
        if self.cp.fenced {
            return Err("storage_unavailable");
        }
        if !self.tipping.insert(uid) {
            return Err("tip_pending");
        }
        let pool = self.pool.clone();
        let code = self.saved.code.clone();
        tokio::spawn(async move {
            let paid = dealer_tip::pay(&pool, uid, request).await;
            let tip = DealerTip {
                user: uid,
                conn,
                id,
                dealer,
                paid,
            };
            R::hub().send(&code, Cmd::Game(DealerDone::Tip(tip))).await;
        });
        Ok(())
    }

    async fn tipped(&mut self, tip: DealerTip) {
        self.tipping.remove(&tip.user);
        if tip.paid == Ok(true) {
            R::keep_company(&mut self.saved.round, tip.user, tip.dealer);
            self.saved.round.revision += 1;
            self.human_activity = true;
            let name = self
                .saved
                .seats
                .seat_of(tip.user)
                .and_then(|i| self.saved.seats[i].as_ref())
                .map(|seat| seat.name.clone());
            self.boundary().await;
            if let Some(name) = name {
                let event = json!({"t":"dealer_tip","name":name,"dealer":tip.dealer});
                self.fan_out(&event.to_string(), None);
            }
        }
        self.reply(tip.user, tip.conn, tip.id, tip.paid.map(|_| ()));
    }

    async fn remove_bot(&mut self, bot: Uuid) -> Result<(), &'static str> {
        if self.humans().len() != 1 {
            return Err("not_alone");
        }
        if !R::remove_bot(&mut self.saved.round, bot) {
            return Err("invalid_target");
        }
        for seat in &mut self.saved.seats {
            if seat.as_ref().is_some_and(|s| s.bot == Some(bot)) {
                *seat = None;
            }
        }
        self.saved.round.revision += 1;
        self.human_activity = true;
        self.boundary().await;
        Ok(())
    }

    fn throw(
        &mut self,
        uid: Uuid,
        revision: i64,
        target: usize,
        target_key: &str,
        item: crate::protocol::ThrowItem,
    ) -> Result<String, &'static str> {
        if revision != self.state().revision {
            return Err("throw_invalid_target");
        }
        if !crate::entitlement::may_throw(&self.pool, uid, item) {
            return Err("throw_requires_tier");
        }
        let keys = self.keys();
        let from = keys
            .iter()
            .position(|k| *k == format!("user:{uid}"))
            .ok_or("throw_invalid_target")?;
        let occupied = keys.get(target).is_some_and(|k| k == target_key);
        let round = self.state().round_id.to_string();
        self.saved
            .round
            .throws
            .throw(uid, from, target, occupied, item, round)
    }

    async fn client(&mut self, uid: Uuid, conn: u64, msg: DealerMsg<DealerBet<R::Wager>>) {
        match msg {
            DealerMsg::Ping => self.ack(uid, conn, json!({"t":"pong"})),
            DealerMsg::Sync => self.frame_to(uid, conn),
            DealerMsg::ShuffleSeed { id, body } => {
                let result = match R::shuffle_seed(
                    &mut self.saved.round,
                    uid,
                    &body.commitment,
                    body.client_seed,
                    now_ms(),
                ) {
                    Ok(true) => {
                        if self.save_checkpoint().await {
                            Ok(())
                        } else {
                            Err("storage_unavailable")
                        }
                    }
                    Ok(false) => Ok(()),
                    Err(error) => Err(error),
                };
                self.reply(uid, conn, id, result);
            }
            DealerMsg::Place { id, body } => self.place(uid, conn, id, body).await,
            DealerMsg::BuyIn {
                id,
                units,
                revision,
            } => {
                let result = self.buy_in(uid, units, revision).await;
                self.reply(uid, conn, id, result);
            }
            DealerMsg::RemoveBot { id, bot_id } => {
                let result = self.remove_bot(bot_id).await;
                self.reply(uid, conn, id, result);
            }
            DealerMsg::Tip {
                id,
                request,
                dealer,
            } => {
                if let Err(code) = self.tip(uid, conn, id, request, dealer) {
                    self.reply(uid, conn, id, Err(code));
                }
            }
            DealerMsg::Standings { id, limit, offset } => {
                let mut page = self.state().standings.records_page(
                    uid,
                    true,
                    crate::pagination::Query { limit, offset },
                );
                page["t"] = json!("standings");
                page["id"] = json!(id);
                self.ack(uid, conn, page);
            }
            DealerMsg::ThrowItem {
                revision,
                target_seat,
                target_key,
                item,
            } => match self.throw(uid, revision, target_seat, &target_key, item) {
                Ok(payload) => self.fan_out(&payload, None),
                Err(code) => self.ack(uid, conn, json!({"t":"error","code":code})),
            },
        }
    }

    fn reply(&self, uid: Uuid, conn: u64, id: u64, result: Result<(), &'static str>) {
        let payload = match result {
            Ok(()) => json!({"t":"ack","id":id,"revision":self.state().revision}),
            Err(code) => json!({"t":"ack","id":id,"error":code}),
        };
        self.ack(uid, conn, payload);
    }

    fn attach(
        &mut self,
        uid: Uuid,
        name: String,
        conn: u64,
        out: crate::game_socket::Sender,
        reserve_only: bool,
    ) -> Result<bool, RoomError> {
        let now = now_ms();
        let new_seat = match self.saved.seats.seat_of(uid) {
            Some(i) => i,
            None => {
                if self.closing || self.state().clock.expired(now) {
                    return Err(RoomError::RoomNotFound);
                }
                let i = self
                    .saved
                    .seats
                    .iter()
                    .position(Option::is_none)
                    .or_else(|| (self.saved.opts.solo && R::MAX_MEMBERS > 1).then_some(1))
                    .ok_or(RoomError::RoomFull)?;
                if self.beans() {
                    // A gold-bean seat needs beans for the smallest wager.
                    let available = crate::beans_read_memory::with_admission_wallet(
                        &self.pool,
                        uid,
                        |available, _, _| Ok(available),
                    )
                    .map_err(|_| RoomError::StorageUnavailable)?;
                    if available < R::MIN_STAKE {
                        return Err(RoomError::InsufficientBeans);
                    }
                }
                if self.saved.opts.solo {
                    self.saved.seats.resize_with(R::MAX_MEMBERS, || None);
                    self.saved.opts.solo = false;
                }
                self.saved.seats[i] = Some(DealerSeat::human(uid, name));
                self.saved.round.revision += 1;
                self.human_activity = true;
                return self.admit(i, conn, out, reserve_only).map(|()| true);
            }
        };
        self.admit(new_seat, conn, out, reserve_only)
            .map(|()| false)
    }

    fn admit(
        &mut self,
        seat: usize,
        conn: u64,
        out: crate::game_socket::Sender,
        reserve_only: bool,
    ) -> Result<(), RoomError> {
        if reserve_only {
            return Ok(());
        }
        let history = self.release_history();
        admit_socket(
            self.saved.seats[seat].as_mut().expect("seat"),
            conn,
            out,
            history,
            |_| {},
        )
    }

    fn leave(&mut self, uid: Uuid) {
        let Some(i) = self.saved.seats.seat_of(uid) else {
            return;
        };
        // An open wager stays and settles with its round; only the seat goes.
        self.saved.seats.vacate(i);
        if let Some(owner) = self
            .cp
            .membership_leases()
            .iter()
            .find(|owner| owner.user == uid)
        {
            R::hub().unbind_owned(owner);
        }
        if self.saved.host == uid {
            if let Some(next) = self.saved.seats.next_host() {
                self.saved.host = next;
            }
        }
        self.saved.round.revision += 1;
    }
}

impl<R: DealerRoom> GameRoom for DealerTable<R> {
    const GAME: &'static str = R::GAME;
    type Options = DealerOptions;
    type Msg = DealerMsg<DealerBet<R::Wager>>;
    type Extra = DealerDone;
    type Seat = DealerSeat;

    fn hub() -> &'static Hub<Self> {
        R::hub()
    }

    fn options_valid(opts: &DealerOptions) -> bool {
        (opts.pair_bets.is_none() || R::GAME == "baccarat")
            && (!opts.solo || (R::SOLO_PRACTICE && opts.bots == 0 && !opts.beans))
            && (!opts.public_matchmaking || (opts.beans && !opts.solo && opts.bots == 0))
    }

    fn open(
        code: String,
        opts: DealerOptions,
        pool: PgPool,
        host: Uuid,
        host_name: String,
    ) -> Self {
        let now = now_ms();
        let bots = usize::from(opts.bots)
            .min(super::dealer_bots::MAX_BOTS)
            .min(R::MAX_MEMBERS - 1);
        let mut round = R::new_state(now, bots, &opts);
        round.clock = RoomClock::new(opts.duration_secs.unwrap_or(3600));
        round.clock.start(now);
        round.revision = 1;
        let mut seats = vec![None; if opts.solo { 1 } else { R::MAX_MEMBERS }];
        seats[0] = Some(DealerSeat::human(host, host_name));
        for (seat, bot) in seats.iter_mut().skip(1).zip(&round.bots) {
            *seat = Some(DealerSeat {
                kind: SeatKind::Bot,
                name: bot.name.clone(),
                bot: Some(bot.id),
                conns: Conns::new(),
                absent_since: None,
                leaving: false,
            });
        }
        let mut room = Self {
            reminders: Default::default(),
            cp: Checkpoint::new(R::GAME, code.clone(), pool.clone()),
            pool,
            saved: Saved {
                version: 1,
                code,
                host,
                opts,
                seats,
                round,
            },
            closing: false,
            spectators: Spectators::default(),
            human_activity: false,
            pending_acceptances: HashMap::new(),
            tipping: HashSet::new(),
            wallets: HashMap::new(),
            shown_bots: HashSet::new(),
            resync_at: None,
            retry_at: 0,
            _game: PhantomData,
        };
        room.mark_shown_bots(now);
        room
    }

    fn from_checkpoint(
        pool: PgPool,
        code: &str,
        revision: i64,
        value: Value,
    ) -> Result<Self, sqlx::Error> {
        let mut saved: Saved<R> = crate::game_checkpoint::decode(value.clone())?;
        if saved.version != 1
            || saved.code != code
            || revision < 1
            || !Self::options_valid(&saved.opts)
            || saved.seats.len() != if saved.opts.solo { 1 } else { R::MAX_MEMBERS }
        {
            return Err(sqlx::Error::Protocol(format!(
                "invalid {} checkpoint",
                R::GAME
            )));
        }
        let now = now_ms();
        // The discarded round's evidence must survive replacing its state.
        let planned = crate::release_handoff::rooms::restoring(R::GAME, code).is_some();
        let voided = if !planned && saved.round.result.is_none() {
            tracing::warn!(game = R::GAME, %code, "dealer_round_abandoned_by_restart");
            R::void_evidence(&saved.round, "server_restart", now).map_err(sqlx::Error::Protocol)?
        } else {
            None
        };
        R::restore(&mut saved.round, now, planned);
        for seat in saved.seats.iter_mut().flatten() {
            if seat.user_id().is_some() {
                seat.absent_since = Some(Instant::now());
            }
        }
        let mut room = Self {
            reminders: Default::default(),
            cp: Checkpoint::new(R::GAME, code.into(), pool.clone()),
            pool,
            saved,
            closing: false,
            spectators: Spectators::default(),
            human_activity: false,
            pending_acceptances: HashMap::new(),
            tipping: HashSet::new(),
            wallets: HashMap::new(),
            shown_bots: HashSet::new(),
            resync_at: None,
            retry_at: 0,
            _game: PhantomData,
        };
        room.mark_shown_bots(now);
        let members = room.checkpoint_members();
        room.cp.adopt(revision, value, members);
        room.cp.pending = voided;
        Ok(room)
    }

    async fn recover(&mut self) -> Result<(), sqlx::Error> {
        Ok(())
    }

    fn code(&self) -> &str {
        &self.saved.code
    }
    fn pool(&self) -> &PgPool {
        &self.pool
    }
    fn seats(&self) -> &Vec<Option<DealerSeat>> {
        &self.saved.seats
    }
    fn seats_mut(&mut self) -> &mut Vec<Option<DealerSeat>> {
        &mut self.saved.seats
    }
    fn release_broadcast(&mut self) {
        self.broadcast();
    }
    fn release_history(&self) -> String {
        self.reminders.history_payload()
    }
    fn closing(&self) -> bool {
        self.closing
    }
    fn in_play(&self) -> bool {
        self.state().open_bets()
    }
    fn admin_started(&self) -> bool {
        true
    }
    fn admin_expires_at_ms(&self) -> Option<i64> {
        self.state().clock.expires_at_ms
    }
    fn expired(&self) -> bool {
        self.state().clock.expired(now_ms())
    }
    fn private_room(&self) -> bool {
        !self.saved.opts.public_matchmaking
    }
    fn public_table(&self) -> Option<super::public_tables::Summary> {
        if !self.saved.opts.public_matchmaking
            || self.closing
            || self.expired()
            || !self.cp.healthy()
        {
            return None;
        }
        let seated: Vec<_> = self
            .saved
            .seats
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i as u8, s.as_ref()?.user_id())))
            .collect();
        Some(super::public_tables::Summary {
            standard_rules: true,
            game: R::GAME,
            code: self.saved.code.clone(),
            seats_total: self.saved.seats.len(),
            seats_active: seated.iter().filter(|(_, user)| user.is_some()).count(),
            seated,
            seats: Vec::new(),
            ante: R::MIN_STAKE as u64,
            buy_in: R::MIN_STAKE as u64,
            hands_played: (self.state().round_no - 1).clamp(0, u32::MAX as i64) as u32,
            expires_at_ms: self.state().clock.expires_at_ms,
            is_mine: false,
        })
    }
    async fn prepare_idle_close(&mut self) -> bool {
        !self.in_play() && self.journal_void("room_closed", now_ms()).await
    }
    async fn prepare_expiry_close(&mut self) -> bool {
        self.journal_void("room_closed", now_ms()).await
    }
    fn close_idle(&mut self) {
        self.closing = true;
    }
    fn keeper(&self) -> &Checkpoint {
        &self.cp
    }
    fn keeper_mut(&mut self) -> &mut Checkpoint {
        &mut self.cp
    }
    fn checkpoint_state(&self) -> Value {
        let mut value = serde_json::to_value(&self.saved).expect("dealer checkpoint");
        value["bean_match"] = self.checkpoint_bean_match();
        value
    }
    fn next_deadline(&self) -> Option<Instant> {
        let now = now_ms();
        let state = self.state();
        let watched = self.watched_by_seat() || !self.spectators.is_empty();
        let mut due = Vec::with_capacity(4);
        if state.result.is_none() || (self.watched_by_seat() && !state.clock.expired(now)) {
            due.push(state.deadline_ms);
        }
        if watched {
            due.extend(R::next_reveal_ms(state, now));
        }
        due.extend(state.clock.expires_at_ms.filter(|at| *at > now));
        due.extend(self.resync_at);
        let at = due.into_iter().min()?.max(self.retry_at);
        let wait = u64::try_from(at.saturating_sub(now)).unwrap_or(0);
        Some(Instant::now() + Duration::from_millis(wait))
    }
    fn restore_release_timers(&mut self, state: &Value, elapsed_ms: i64) {
        if let Ok(mut frozen) = serde_json::from_value::<Saved<R>>(state.clone()) {
            if frozen.round.round_id != self.saved.round.round_id {
                return;
            }
            R::shift_release_clocks(&mut frozen.round, elapsed_ms);
            self.saved.round.deadline_ms = frozen.round.deadline_ms;
            self.saved.round.clock = frozen.round.clock;
            // Only bots still at the table (one may have stood up since the freeze).
            let seated: HashSet<Uuid> = self.saved.round.bots.iter().map(|bot| bot.id).collect();
            frozen.round.bot_bets.retain(|bot, _| seated.contains(bot));
            self.saved.round.bot_bets = frozen.round.bot_bets;
        }
        self.mark_shown_bots(now_ms());
    }
    fn spectators_mut(&mut self) -> Option<&mut Spectators> {
        Some(&mut self.spectators)
    }
    fn spectator_frame(&self, _user_id: Uuid) -> Option<String> {
        Some(self.spectator_view().to_string())
    }
    fn take_human_activity(&mut self) -> bool {
        std::mem::take(&mut self.human_activity)
    }
    fn holds_seat(&self, user_id: Uuid) -> bool {
        self.saved.seats.seat_of(user_id).is_some()
    }
    fn is_durable_completion(cmd: &Cmd<Self>) -> bool {
        matches!(cmd, Cmd::Game(_))
    }
    async fn handle(&mut self, cmd: Cmd<Self>) {
        match cmd {
            Cmd::Attach {
                reserve_only,
                user_id,
                name,
                conn_id,
                out,
                reply,
                ..
            } => match self.attach(user_id, name, conn_id, out, reserve_only) {
                Ok(new_seat) => {
                    let _ = reply.send(Ok(()));
                    if new_seat {
                        if self.spectators.seated(user_id) {
                            super::announce_spectators(self);
                        }
                        self.boundary().await;
                    } else {
                        self.frame_to(user_id, conn_id);
                    }
                    // A watched table deals its next round.
                    self.tick(now_ms()).await;
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Cmd::Detach { user_id, conn_id } => {
                self.saved.seats.detach(user_id, conn_id);
            }
            Cmd::Client {
                user_id,
                conn_id,
                msg,
            } => {
                let seated = self
                    .saved
                    .seats
                    .seat_of(user_id)
                    .and_then(|i| self.saved.seats[i].as_ref())
                    .is_some_and(|s| s.conns.contains_key(&conn_id));
                if seated && !self.closing {
                    self.client(user_id, conn_id, msg).await;
                }
            }
            Cmd::Leave { user_id, reply } => {
                self.leave(user_id);
                self.boundary().await;
                let _ = reply.send(());
            }
            Cmd::Game(DealerDone::Wager(done)) => self.publish_persisted_wager(done),
            Cmd::Game(DealerDone::Tip(tip)) => self.tipped(tip).await,
            // Dealer rooms have no chat to mute.
            Cmd::ChatMute(request) => {
                let _ = request.reply.send(Err("chat_unavailable"));
            }
            Cmd::ModeratorReminder {
                target,
                copy,
                private,
            } => {
                if self.saved.seats.seat_of(target).is_some() {
                    let (zh, en) = copy;
                    if private {
                        let payload = super::chat::ChatRoom::private_notice(zh, en);
                        self.saved.seats.send_user(target, &payload);
                    } else {
                        let payload = self.reminders.notice(zh, en);
                        self.fan_out(&payload, None);
                    }
                }
            }
            Cmd::PodiumArrival {
                target,
                style,
                copy,
            } => {
                if self.saved.seats.seat_of(target).is_some() {
                    let payload = self.reminders.official(style, copy.0, copy.1);
                    self.fan_out(&payload, None);
                }
            }
            // Only card rooms offer the seat-card gift.
            Cmd::Gift { .. } => {}
            // A fair-play lead about players at this table (a shared IP or
            // nearby devices) is posted like in every other room.
            Cmd::Notice {
                users,
                reason,
                scanned_session,
            } => {
                let message = self.saved.seats.integrity_reminder(
                    &users,
                    &reason,
                    scanned_session.is_some_and(|scan| scan.new_case),
                );
                if let Some((zh, en)) = message {
                    let payload = self.reminders.notice(zh, en);
                    self.fan_out(&payload, None);
                }
            }
        }
    }
    async fn on_timer(&mut self) {
        let now = now_ms();
        let due = now >= self.state().deadline_ms;
        let acted = self.tick(now).await;
        // A due deadline that could not act (no seat watching yet, a refused
        // settlement) waits instead of spinning.
        self.retry_at = if due && !acted { now + RESYNC_MS } else { 0 };
        if self.watched_by_seat() || !self.spectators.is_empty() {
            self.reveal_bots(now);
        }
        // A refused save fences the room with the unsaved round still in
        // memory; restore voids that round, so its result is never sent.
        if !self.cp.fenced && self.resync_at.is_some_and(|at| at <= now) {
            self.broadcast();
        }
    }
}

impl<R: DealerRoom> super::handlers::CreateRoom for DealerTable<R> {
    fn solo_vs_bots(opts: &DealerOptions) -> bool {
        opts.solo && Self::options_valid(opts)
    }
    fn beans(opts: &DealerOptions) -> bool {
        opts.beans
    }
    fn duration_secs(opts: &mut DealerOptions) -> &mut Option<u32> {
        &mut opts.duration_secs
    }
    fn precheck(opts: &DealerOptions) -> Option<RoomError> {
        (opts.public_matchmaking || !Self::options_valid(opts)).then_some(RoomError::InvalidOptions)
    }
    /// A gold-bean host needs beans for the smallest wager.
    async fn admit(pool: &PgPool, user_id: Uuid, opts: &DealerOptions) -> Result<(), Response> {
        if !opts.beans {
            return Ok(());
        }
        let available =
            crate::beans_read_memory::with_admission_wallet(pool, user_id, |available, _, _| {
                Ok(available)
            })
            .map_err(|_| {
                super::handlers::room_error::<Self>(RoomError::StorageUnavailable, user_id)
            })?;
        if available < R::MIN_STAKE {
            return Err(super::handlers::room_error::<Self>(
                RoomError::InsufficientBeans,
                user_id,
            ));
        }
        Ok(())
    }
}

/// `GET /api/games/<game>/profile`: the bean wallet, the stake limits and the
/// rooms the caller holds.
pub async fn profile<R: DealerRoom>(State(s): State<AppState>, auth: AuthUser) -> Response {
    if let Some(r) = super::handlers::ensure_restored::<DealerTable<R>>(auth.user_id) {
        return r;
    }
    match crate::bean_ledger::read_wallet(&s.pool, auth.user_id).await {
        Ok(wallet) => {
            let mut body = json!({"wallet": wallet, "min_stake": R::MIN_STAKE,
                "max_stake": R::max_stake(WalletUnit::Beans)});
            super::handlers::room_fields::<DealerTable<R>>(auth.user_id, &mut body);
            Json(body).into_response()
        }
        Err(e) => super::handlers::internal_error::<DealerTable<R>>(e),
    }
}

/// `GET /api/games/<game>/ledger`: this game's own bean rounds.
pub async fn ledger<R: DealerRoom>(
    State(s): State<AppState>,
    auth: AuthUser,
    Query(query): Query<crate::pagination::Query>,
) -> Response {
    match crate::bean_ledger::game_plays(&s.pool, auth.user_id, R::GAME, query).await {
        Ok(entries) => Json(json!({"entries": entries})).into_response(),
        Err(e) => super::handlers::internal_error::<DealerTable<R>>(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sicbo::{
        room::{SicboRoom, Wager},
        Side,
    };

    fn round_views<R: DealerRoom>(state: &DealerState<R>, user: Uuid, now: i64) -> (Value, Value) {
        let mut view = DealerView::new::<R>("test", state, &[(user, "Player")], now, 1);
        view.seat::<R>(state, user, (100, 100));
        let seat = json!(view.frame::<R>(state));
        view.spectator::<R>(state, 1);
        let spectator = json!(view.frame::<R>(state));
        assert_eq!(spectator["spectator"], true);
        for field in ["balance", "available", "bet", "delta"] {
            assert!(spectator[field].is_null(), "{field}");
        }
        (seat, spectator)
    }

    fn bet_at_close<R: DealerRoom>(user: Uuid, bet: R::Wager, close: i64) -> DealerState<R> {
        let opts = serde_json::from_value(json!({"beans":true})).unwrap();
        let mut state = R::new_state(1_000, 0, &opts);
        let request = DealerBet {
            round_id: state.round_id,
            bet_revision: 0,
            commitment: R::commitment(&state).map(str::to_owned),
            client_seed: Some("ab".repeat(32)),
            bet: Some(bet.clone()),
        };
        let admitted = admit_bet::<R>(&state, user, request, close - 1)
            .unwrap()
            .unwrap();
        apply_bet::<R>(&mut state, user, admitted);
        for now in [close - 1, close] {
            let (seat, spectator) = round_views::<R>(&state, user, now);
            assert_eq!(seat["bet"], json!(bet));
            assert_eq!(seat["available"], 100 - R::stake(&bet));
            for view in [seat, spectator] {
                assert_eq!(view["phase"], "betting");
                assert_eq!(view["bet_close_ms"], close);
                assert!(view["result"].is_null());
                assert_eq!(view["history"], json!([]));
            }
        }
        let cancel = DealerBet {
            round_id: state.round_id,
            bet_revision: 1,
            commitment: R::commitment(&state).map(str::to_owned),
            client_seed: None,
            bet: None,
        };
        assert!(matches!(
            admit_bet::<R>(&state, user, cancel, close),
            Err("bet_closed")
        ));
        state
    }

    #[test]
    fn settlement_audit_only_counts_the_finished_round() {
        let user = Uuid::from_u128(7);
        let mut state = bet_at_close::<SicboRoom>(
            user,
            Wager {
                side: Side::Big,
                stake: 5,
            },
            9_000,
        );
        let void =
            crate::game_hub::dealer_evidence::void_evidence::<SicboRoom>(&state, "room_closed");
        let Some(crate::game_checkpoint::Settlement::Dealer(journal)) = void else {
            panic!("expected a void receipt");
        };
        assert_eq!(journal.settled_round_id(), None);
        let round = crate::sicbo::room::settle_fixture(&mut state, user);
        let id = round.round_id;
        let paid = Settled::<SicboRoom> { round, hand: None };
        assert_eq!(paid.settled_round_id(), Some(id));
    }

    #[test]
    fn game_rule_sicbo_bet_lock_and_round_views() {
        let user = Uuid::new_v4();
        let bet = Wager {
            side: Side::Big,
            stake: 5,
        };
        let mut state = bet_at_close::<SicboRoom>(user, bet, 9_000);
        assert_eq!(state.deadline_ms, 10_000);
        let round = crate::sicbo::room::settle_fixture(&mut state, user);
        let (seat, spectator) = round_views::<SicboRoom>(&state, user, state.deadline_ms - 1);
        let dice = json!(round.result.dice);
        for view in [&seat, &spectator] {
            assert_eq!(view["phase"], "result");
            assert!(view["bet_close_ms"].is_null());
            assert_eq!(view["history"][0]["dice"], dice);
            assert_eq!(view["result"]["dice"], dice);
        }
        assert_eq!(seat["result"]["fairness"]["stake"], 5);
        assert!(spectator["result"]["fairness"]["stake"].is_null());
        let next = state.deadline_ms;
        SicboRoom::reopen(&mut state, next);
        let (seat, spectator) = round_views::<SicboRoom>(&state, user, next);
        for view in [seat, spectator] {
            assert_eq!(view["phase"], "betting");
            assert!(view["result"].is_null());
            assert_eq!(view["history"][0]["dice"], dice);
        }
    }

    #[test]
    fn game_rule_sicbo_player_and_public_replay_match_the_round_receipt() {
        let user = Uuid::new_v4();
        let mut state = SicboRoom::new_state(
            1_000,
            0,
            &serde_json::from_value(json!({"beans":true})).unwrap(),
        );
        let bet = Wager {
            side: Side::Big,
            stake: 5,
        };
        state.bets.insert(user, bet);
        state.player_seeds.insert(user, "ab".repeat(32));
        let round = crate::sicbo::room::settle_fixture(&mut state, user);
        let (seat, spectator) = round_views::<SicboRoom>(&state, user, state.deadline_ms - 1);
        let receipt = SicboRoom::round_receipt(&round);
        let player = draw_games::verify(&seat["result"]["fairness"]).unwrap();
        let public = draw_games::verify(&spectator["result"]["fairness"]).unwrap();
        // The road repeats the roll, not its proof.
        assert!(seat["history"][0].get("fairness").is_none());
        assert_eq!(seat["history"], spectator["history"]);
        for field in ["dice", "total", "triple"] {
            assert_eq!(player[field], receipt[field]);
            assert_eq!(public[field], receipt[field]);
            assert_eq!(seat["history"][0][field], receipt[field]);
        }
        let [a, b, c] = round.result.dice;
        let won = (a != b || b != c) && a + b + c >= 11;
        let net = if won { 5 } else { -5 };
        assert_eq!(round.bettors, vec![(user, bet, net)]);
        let personal = SicboRoom::bettor_receipt(&round, user, &bet, net);
        for item in [&player, &personal["fairness"]] {
            assert_eq!(item["stake"], 5);
            assert_eq!(item["won"], won);
            assert_eq!(item["delta"], net);
        }
        assert_eq!(seat["delta"], net);
        assert!(public.get("stake").is_none());
    }

    #[test]
    fn game_rule_roulette_bet_lock_and_published_pocket() {
        use crate::roulette::room::RouletteRoom;
        use draw_games::roulette::{Selection, Wager};
        let user = Uuid::new_v4();
        let bet = vec![Wager {
            selection: Selection::Number { value: 12 },
            amount: 5,
        }];
        let mut state = bet_at_close::<RouletteRoom>(user, bet, 11_000);
        assert_eq!(state.deadline_ms, 11_000);
        // Project a completed spin from the room road, without the persistence worker.
        state.add_history(
            json!({"round_no":1, "number":12, "fairness":{"kind":"roulette-room","number":12}}),
            20,
        );
        state.result = Some(12);
        state.settle_wagers(
            |bet| draw_games::roulette::payout(bet, 12) - RouletteRoom::stake(bet),
            10,
        );
        let (seat, spectator) = round_views::<RouletteRoom>(&state, user, 11_000);
        for view in [&seat, &spectator] {
            assert_eq!(view["phase"], "result");
            assert!(view["bet_close_ms"].is_null());
            assert_eq!(view["history"][0]["number"], 12);
            assert_eq!(view["result"]["number"], 12);
            assert_eq!(view["result"]["fairness"]["number"], 12);
        }
        assert_eq!(seat["delta"], 175);
        assert_eq!(seat["result"]["fairness"]["stake"], 5);
        assert_eq!(seat["result"]["fairness"]["payout"], 180);
        assert!(spectator["result"]["fairness"]["wagers"].is_null());
        RouletteRoom::reopen(&mut state, 18_000);
        let (seat, spectator) = round_views::<RouletteRoom>(&state, user, 18_000);
        for view in [seat, spectator] {
            assert_eq!(view["phase"], "betting");
            assert!(view["result"].is_null());
            assert_eq!(view["history"][0]["number"], 12);
        }
    }

    #[test]
    fn baccarat_pair_bets_follow_room_options() {
        use crate::baccarat::{
            room::{test_wagering_state, Baccarat},
            rules::Bets,
        };

        let now = draw_games::beacon::round_time_ms(2);
        let user = Uuid::new_v4();
        let create = |options| {
            let options: DealerOptions = serde_json::from_value(options).unwrap();
            test_wagering_state(&options, now)
        };
        let on = create(json!({}));
        let off = create(json!({"pair_bets": false, "beans": true}));
        let wager = |state: &DealerState<Baccarat>, bet| DealerBet {
            round_id: state.round_id,
            bet_revision: 0,
            commitment: Baccarat::commitment(state).map(str::to_owned),
            client_seed: None,
            bet: Some(bet),
        };
        for data in [
            json!({"any_pair": 20}),
            json!({"player_pair": 20}),
            json!({"banker_pair": 20}),
        ] {
            let bet: Bets = serde_json::from_value(data).unwrap();
            assert!(matches!(
                admit_bet::<Baccarat>(&on, user, wager(&on, bet), now),
                Ok(Some(Admitted { stake: 20, .. }))
            ));
            assert!(matches!(
                admit_bet::<Baccarat>(&off, user, wager(&off, bet), now),
                Err("invalid_bet")
            ));
        }
        let dragon = Bets {
            dragon7: 20,
            ..Bets::default()
        };
        assert!(matches!(
            admit_bet::<Baccarat>(&off, user, wager(&off, dragon), now),
            Ok(Some(Admitted { stake: 20, .. }))
        ));
    }

    #[test]
    fn yuxiaxie_caps_the_combined_bean_wager() {
        use crate::yuxiaxie::{
            room::{Wager, YuxiaxieRoom},
            Symbol,
        };

        let user = Uuid::new_v4();
        for (beans, limit) in [(true, 100_000_000), (false, YuxiaxieRoom::MAX_STAKE)] {
            let options = serde_json::from_value(json!({ "beans": beans })).unwrap();
            let state = YuxiaxieRoom::new_state(0, 0, &options);
            assert_eq!(
                YuxiaxieRoom::public_fields("test", &state, 0)["max_stake"],
                limit
            );
            let wager = |prawn| DealerBet {
                round_id: state.round_id,
                bet_revision: 0,
                commitment: YuxiaxieRoom::commitment(&state).map(str::to_owned),
                client_seed: Some("01".repeat(32)),
                bet: Some(Wager(
                    [(Symbol::Fish, 60_000_000), (Symbol::Prawn, prawn)].into(),
                )),
            };
            assert!(matches!(
                admit_bet::<YuxiaxieRoom>(&state, user, wager(40_000_000), 0),
                Ok(Some(Admitted {
                    stake: 100_000_000,
                    ..
                }))
            ));
            let over = admit_bet::<YuxiaxieRoom>(&state, user, wager(40_000_001), 0);
            if beans {
                assert!(matches!(over, Err("invalid_bet")));
            } else {
                assert!(matches!(
                    over,
                    Ok(Some(Admitted {
                        stake: 100_000_001,
                        ..
                    }))
                ));
            }
        }
    }

    #[test]
    fn public_dealer_table_is_a_bot_free_bean_room_the_create_api_refuses() {
        use crate::game_hub::handlers::CreateRoom;
        let public: DealerOptions =
            serde_json::from_value(json!({"beans":true,"public_matchmaking":true})).unwrap();
        assert!(DealerTable::<SicboRoom>::options_valid(&public));
        assert_eq!(
            DealerTable::<SicboRoom>::precheck(&public),
            Some(RoomError::InvalidOptions)
        );
        for refused in [
            json!({"public_matchmaking":true}),
            json!({"beans":true,"bots":1,"public_matchmaking":true}),
        ] {
            let opts: DealerOptions = serde_json::from_value(refused).unwrap();
            assert!(!DealerTable::<SicboRoom>::options_valid(&opts));
        }
        // A private room's checkpoint keeps its old shape.
        let private: DealerOptions = serde_json::from_value(json!({"beans":true})).unwrap();
        assert!(serde_json::to_value(private)
            .unwrap()
            .get("public_matchmaking")
            .is_none());
    }

    #[test]
    fn sicbo_cap_applies_only_to_new_bean_wagers() {
        let user = Uuid::new_v4();
        let mut beans = SicboRoom::new_state(
            0,
            0,
            &serde_json::from_value(json!({"beans": true})).unwrap(),
        );
        let points = SicboRoom::new_state(0, 0, &serde_json::from_value(json!({})).unwrap());
        let seed = "ab".repeat(32);
        let request = |state: &DealerState<SicboRoom>, stake| DealerBet {
            round_id: state.round_id,
            bet_revision: 0,
            commitment: SicboRoom::commitment(state).map(str::to_owned),
            client_seed: Some(seed.clone()),
            bet: Some(Wager {
                side: Side::Big,
                stake,
            }),
        };
        assert!(matches!(
            admit_bet::<SicboRoom>(&beans, user, request(&beans, 100_000_000), 0),
            Ok(Some(_))
        ));
        assert!(matches!(
            admit_bet::<SicboRoom>(&beans, user, request(&beans, 100_000_001), 0),
            Err("invalid_bet")
        ));
        assert!(matches!(
            admit_bet::<SicboRoom>(&points, user, request(&points, 100_000_001), 0),
            Ok(Some(_))
        ));

        let old = request(&beans, 100_000_001);
        beans.bets.insert(user, old.bet.unwrap());
        beans.player_seeds.insert(user, seed.clone());
        assert!(matches!(
            admit_bet::<SicboRoom>(&beans, user, old, 0),
            Ok(None)
        ));
        assert_eq!(SicboRoom::stake(&beans.bets[&user]), 100_000_001);
        assert_eq!(
            SicboRoom::public_fields("test", &beans, 0)["max_stake"],
            json!(100_000_000)
        );
        assert_eq!(
            SicboRoom::public_fields("test", &points, 0)["max_stake"],
            json!(SicboRoom::MAX_STAKE)
        );

        let settled = crate::sicbo::room::settle_fixture(&mut beans, user);
        assert_eq!(settled.bettors[0].2.abs(), 100_000_001);
    }
}
