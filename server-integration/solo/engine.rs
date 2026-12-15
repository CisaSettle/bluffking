//! Admission and replies of solo plays. The only SQL here is off the ordinary
//! path: a resend's ledger lookup and the local multi-backend wallet check.
use std::{
    collections::HashMap,
    fs::File,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use axum::{body::Bytes, http::StatusCode};
use draw_games::proof::{self, Reveal};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{Outcome, Refusal, SoloGame};
use crate::{
    app_state::AppState, bean_ledger, beans_read_memory as memory, db_writer::PgPool,
    draw_fairness::Challenge, read_cache::BoundedTtlCache,
};

type OfferKey = (Uuid, &'static str, Uuid);

/// A lost or expired offer cannot draw again. Accepted plays are recovered
/// from the ordinary receipt path, independently of the offer cache.
pub(super) fn offer(pool: &PgPool, user: Uuid, game: &'static str) -> Result<Value, Refusal> {
    let id = Uuid::new_v4();
    let mut seed = [0; 32];
    OsRng.fill_bytes(&mut seed);
    let commitment = proof::commit(game, &id.to_string(), &hex::encode(seed))
        .map_err(|_| Refusal::unavailable())?;
    engine(pool)
        .offers
        .insert((user, game, id), seed, seed.len());
    Ok(json!(commitment))
}

/// Accepted plays waiting for the writer, beyond which plays get `beans_busy`.
const QUEUE: usize = 8192;

// Count each refusal at its source while keeping overload logs bounded.
macro_rules! busy {
    ($reason:literal) => {{
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if count.is_power_of_two() {
            tracing::warn!(reason = $reason, count, "solo_wallet_busy");
        }
        Refusal::busy()
    }};
}

/// One accepted play: its ledger job and, until it is durable, its receipt.
pub(super) struct Play {
    pub owner: Uuid,
    pub record: Uuid,
    pub game: &'static str,
    /// The play row's `detail`: the game's outcome facts with its request id.
    pub detail: Value,
    /// The row's receipt ([`bean_ledger::receipt`]), as memory keeps it.
    pub receipt: Arc<Value>,
    pub delta: i64,
    pub won: bool,
    /// The memory balance right after acceptance.
    balance: AtomicI64,
    /// Holds one count of this backend's local claim on the player.
    claimed: bool,
}

pub(super) struct Engine {
    pool: PgPool,
    jobs: Vec<mpsc::Sender<Arc<Play>>>,
    offers: BoundedTtlCache<OfferKey, [u8; 32]>,
    pub drain: crate::write_behind::Drained,
    /// Accepted plays not yet durable, per player in acceptance order.
    book: Mutex<HashMap<Uuid, Vec<Arc<Play>>>>,
    /// Local multi-backend development only: this backend's exclusive solo
    /// hold per player, with the number of plays it covers.
    local: Mutex<HashMap<Uuid, (File, usize)>>,
}

fn engine(pool: &PgPool) -> Arc<Engine> {
    static ENGINES: OnceLock<Mutex<HashMap<usize, Arc<Engine>>>> = OnceLock::new();
    let mut engines = ENGINES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    engines
        .entry(crate::live_membership::pool_id(pool))
        .or_insert_with(|| {
            let lanes = crate::db_writer::business_writer_count();
            let (jobs, queues): (Vec<_>, Vec<_>) = (0..lanes)
                .map(|lane| mpsc::channel(QUEUE / lanes + usize::from(lane < QUEUE % lanes)))
                .unzip();
            let engine = Arc::new(Engine {
                pool: pool.clone(),
                jobs,
                offers: BoundedTtlCache::new(Duration::from_secs(600), 32_768, 1_048_576),
                drain: crate::write_behind::Drained::register(),
                book: Mutex::default(),
                local: Mutex::default(),
            });
            for queue in queues {
                tokio::spawn(super::writer::run(engine.clone(), queue));
            }
            engine
        })
        .clone()
}

impl Engine {
    pub(super) fn pool(&self) -> &PgPool {
        &self.pool
    }

    fn pending(&self, owner: Uuid, matches: impl Fn(&Play) -> bool) -> Option<Arc<Play>> {
        let book = self.book.lock().unwrap_or_else(|e| e.into_inner());
        book.get(&owner)?.iter().rev().find(|p| matches(p)).cloned()
    }

    /// The writer resolved `play` (durable or abandoned). The bean authority
    /// has already been told, so a resend finds it there.
    pub(super) fn resolved(&self, play: &Play) {
        {
            let mut book = self.book.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = book.get_mut(&play.owner) {
                list.retain(|p| p.record != play.record);
                if list.is_empty() {
                    book.remove(&play.owner);
                }
            }
        }
        if play.claimed {
            self.release_local(play.owner);
        }
    }

    /// Takes (or joins) this backend's exclusive local claim on the player's
    /// wallet. Each claim is released once: by [`LocalClaim`] when the play is
    /// not accepted, by the writer ([`Self::resolved`]) when it is.
    fn claim_local(&self, owner: Uuid) -> Result<Claim, Refusal> {
        if !crate::local_runtime::enabled() {
            return Ok(Claim::None);
        }
        let mut local = self.local.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, plays)) = local.get_mut(&owner) {
            *plays += 1;
            return Ok(Claim::Joined);
        }
        match crate::local_runtime::hold_solo(owner) {
            Ok(Some(file)) => {
                local.insert(owner, (file, 1));
                Ok(Claim::Fresh)
            }
            Ok(None) => Ok(Claim::None),
            // Another local backend has plays of this player in flight.
            Err(_) => Err(Refusal::unavailable()),
        }
    }

    fn release_local(&self, owner: Uuid) {
        let mut local = self.local.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, plays)) = local.get_mut(&owner) {
            *plays -= 1;
            if *plays == 0 {
                local.remove(&owner);
            }
        }
    }
}

#[derive(PartialEq)]
enum Claim {
    /// Not local development.
    None,
    /// This backend already held the claim: its memory is the authority.
    Joined,
    /// Newly taken: another backend may have moved the wallet before.
    Fresh,
}

/// Releases a local claim of a request that was not accepted.
struct LocalClaim<'a> {
    engine: &'a Engine,
    owner: Uuid,
    armed: bool,
}

impl Drop for LocalClaim<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.engine.release_local(self.owner);
        }
    }
}

/// The request envelope every solo play shares.
struct Request {
    owner: Uuid,
    request: Uuid,
    /// The client resends a request whose answer it never saw.
    retry: bool,
    /// The game's own fields.
    rest: Value,
    fairness: Option<Challenge>,
}

/// The shared request envelope of `game`: `owner`, `request_id`, optional
/// `retry`, and an optional `game` that must name this game.
fn envelope(body: &[u8], game: &str) -> Result<Request, Refusal> {
    let invalid = || Refusal::invalid("invalid_bet");
    let mut fields: serde_json::Map<String, Value> =
        serde_json::from_slice(body).map_err(|_| invalid())?;
    if fields
        .remove("game")
        .is_some_and(|named| named.as_str() != Some(game))
    {
        return Err(invalid());
    }
    let mut id = |name: &str| -> Result<Uuid, Refusal> {
        fields
            .remove(name)
            .and_then(|value| serde_json::from_value::<Uuid>(value).ok())
            .ok_or_else(invalid)
    };
    let owner = id("owner")?;
    let request = id("request_id")?;
    if request.is_nil() {
        return Err(invalid());
    }
    let retry = match fields.remove("retry") {
        None => false,
        Some(Value::Bool(retry)) => retry,
        Some(_) => return Err(invalid()),
    };
    let fairness = fields
        .remove("fairness")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| invalid())?;
    Ok(Request {
        owner,
        request,
        retry,
        rest: Value::Object(fields),
        fairness,
    })
}

fn db(error: sqlx::Error) -> Refusal {
    if memory::balance_moved(&error) {
        return Refusal::conflict("balance_changed");
    }
    if memory::is_unavailable(&error) {
        return Refusal::unavailable();
    }
    match &error {
        sqlx::Error::Protocol(code) if code == "lottery_insufficient_balance" => {
            return Refusal::new(StatusCode::PAYMENT_REQUIRED, "insufficient_beans")
        }
        sqlx::Error::Protocol(code) if code == QUEUE_FULL => return busy!("writer_queue_full"),
        // `ensure`: the account is gone or no longer active.
        sqlx::Error::RowNotFound => return Refusal::conflict("account_changed"),
        // A local wallet hold another backend has.
        sqlx::Error::Io(_) => return Refusal::unavailable(),
        _ => {}
    }
    tracing::error!(%error, "solo_play_failed");
    Refusal::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

const QUEUE_FULL: &str = "solo ledger queue full";
const OFFER_UNAVAILABLE: &str = "draw_offer_unavailable";
/// Another play of the same game was admitted after this one was drawn.
const PREVIOUS_MOVED: &str = "solo previous play moved";

/// One drawn play as its ledger row: `detail`, net delta and won flag.
fn draw<G: SoloGame>(
    play: &G::Play,
    stake: i64,
    previous: Option<&Value>,
    request: Uuid,
    reveal: Option<&Reveal>,
) -> Result<(Value, i64, bool), Refusal> {
    let internal = || Refusal::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error");
    let Outcome {
        payout,
        won,
        mut meta,
    } = if let Some(reveal) = reveal {
        let mut entropy = reveal
            .entropy()
            .map_err(|_| Refusal::invalid("invalid_bet"))?;
        G::committed_draw(play, stake, previous, &mut entropy)?
    } else {
        G::draw(play, stake, previous, &mut OsRng)?
    };
    let delta = payout
        .checked_sub(stake)
        .filter(|_| payout >= 0)
        .ok_or_else(internal)?;
    let fairness = reveal.map(|reveal| json!({
        "kind": G::ID, "request_id": request, "reveal": reveal, "result": draw_games::solo::result(G::ID, &meta)
    }));
    let Value::Object(fields) = &mut meta else {
        return Err(internal());
    };
    fields.insert("request_id".into(), json!(request));
    if let Some(fairness) = fairness {
        fields.insert("fairness".into(), fairness);
    }
    Ok((meta, delta, won))
}

/// The wire receipt: the game's reply plus the shared envelope fields.
/// `receipt` is the play row's receipt, `follow_up` its follow-up credit's
/// (`public.wallet_receipt`). `available` is what the player can stake once
/// this backend's pending credits are durable (milliseconds), so a win shows
/// at once.
fn wire<G: SoloGame>(
    owner: Uuid,
    receipt: &Value,
    follow_up: Option<&Value>,
    balance: i64,
    available: Option<i64>,
) -> Value {
    let mut meta = std::borrow::Cow::Borrowed(receipt);
    if let Some(follow_up) = follow_up {
        meta.to_mut()["reward"] = follow_up["reward"].clone();
    }
    let mut reply = G::reply(&meta, balance);
    if (G::ID != "claw" || reply["completed"] == true) && meta.get("fairness").is_some() {
        reply["fairness"] = meta["fairness"].clone();
    }
    reply["owner"] = json!(owner);
    reply["game"] = json!(G::ID);
    reply["available_balance"] = json!(available);
    reply
}

fn is_request(receipt: &Value, request: Uuid) -> bool {
    receipt["request_id"].as_str() == Some(request.to_string().as_str())
}

async fn view(
    pool: &PgPool,
    user: Uuid,
    game: &'static str,
    record: Option<Uuid>,
) -> Result<memory::SoloView, Refusal> {
    memory::read_after_publication(pool, || {
        memory::ensure(pool, user)?;
        memory::solo_view(pool, user, game, record)
    })
    .await
    .map_err(db)
}

/// A committed receipt memory keeps for `record`: the game's newest (a
/// cabinet) or one of its recent entries. Every committed receipt is shown
/// with the current wallet balance (`shown.balance`), never a historical one.
fn kept_receipt(shown: &memory::SoloView, request: Uuid) -> Option<Arc<Value>> {
    shown
        .latest
        .as_ref()
        .filter(|r| is_request(&r.receipt, request))
        .map(|r| r.receipt.clone())
        .or_else(|| shown.receipt.clone())
}

pub(super) async fn play<G: SoloGame>(
    state: AppState,
    user: Uuid,
    body: Bytes,
) -> axum::response::Response {
    super::respond(play_on::<G>(&state.pool, user, &body).await)
}

async fn play_on<G: SoloGame>(pool: &PgPool, user: Uuid, body: &[u8]) -> Result<Value, Refusal> {
    let request = envelope(body, G::ID)?;
    if request.owner != user {
        return Err(Refusal::conflict(G::OWNER_CHANGED));
    }
    if !G::FAIR_DRAW && request.fairness.is_some() {
        return Err(Refusal::invalid("invalid_bet"));
    }
    let play: G::Play =
        serde_json::from_value(request.rest).map_err(|_| Refusal::invalid("invalid_bet"))?;
    let fresh_stake = if request.retry {
        None
    } else {
        Some(G::stake(&play)?)
    };
    let record = G::record_id(user, request.request);
    let engine = engine(pool);
    let replay = |receipt: &Value, follow_up: Option<&Value>, balance, available| {
        let reveal = &receipt["fairness"]["reveal"];
        let same_challenge = match &request.fairness {
            Some(challenge) => {
                reveal["draw_id"] == challenge.offer_id.to_string()
                    && reveal["commitment"] == challenge.commitment
                    && reveal["client_seed"] == challenge.client_seed
            }
            None => reveal.is_null(),
        };
        if receipt["game"] != G::ID || !same_challenge || !G::same_play(&play, receipt) {
            return Err(Refusal::conflict(G::REQUEST_CONFLICT));
        }
        Ok(wire::<G>(user, receipt, follow_up, balance, available))
    };
    // A resend of a play still on its way to the ledger.
    if let Some(found) = engine.pending(user, |p| p.record == record) {
        let shown = view(pool, user, G::ID, None).await?;
        let balance = found.balance.load(Ordering::Acquire);
        return replay(&found.receipt, None, balance, Some(shown.spendable()));
    }
    let taken = engine.claim_local(user)?;
    let mut claim = LocalClaim {
        engine: &engine,
        owner: user,
        armed: taken != Claim::None,
    };
    if taken == Claim::Fresh {
        local_check(pool, user).await?;
    }
    let shown = view(pool, user, G::ID, Some(record)).await?;
    let available = Some(shown.spendable());
    if let Some(receipt) = kept_receipt(&shown, request.request) {
        let follow_up = shown.follow_up.as_deref();
        return replay(&receipt, follow_up, shown.balance, available);
    }
    // A resend that memory no longer holds must say so (`retry`); without it
    // the request is a new play, and if its key is already in the ledger the
    // writer voids it as a duplicate (the client always marks resends).
    if request.retry {
        if let Some(stored) = ledger_play(pool, user, record, request.request).await? {
            let follow_up = stored.follow_up.as_ref();
            return replay(&stored.receipt, follow_up, shown.balance, available);
        }
    }
    let offer_key = (user, G::ID, request.request);
    let invalid_offer = || Refusal::conflict(OFFER_UNAVAILABLE);
    let reveal = if G::FAIR_DRAW {
        let challenge = request.fairness.as_ref().ok_or_else(invalid_offer)?;
        let seed = engine.offers.get(&offer_key).ok_or_else(invalid_offer)?;
        let server_seed = hex::encode(seed);
        let commitment = proof::commit(G::ID, &request.request.to_string(), &server_seed)
            .map_err(|_| invalid_offer())?;
        if challenge.offer_id != request.request || challenge.commitment != commitment.commitment {
            return Err(invalid_offer());
        }
        Some(Reveal {
            commitment,
            server_seed,
            client_seed: challenge.client_seed.clone(),
        })
    } else {
        None
    };
    // Replays return the accepted result even if the current stake rules
    // would refuse the same wager as a new play.
    let stake = match fresh_stake {
        Some(stake) => stake,
        None => G::stake(&play)?,
    };
    if !crate::write_behind::accepting() {
        return Err(Refusal::unavailable());
    }
    // What the client was shown includes credits that commit within
    // milliseconds; a stake only they would cover is resent, not refused.
    let spendable = shown.spendable();
    if stake.all_in.is_some_and(|seen| seen != spendable) {
        return Err(Refusal::conflict("balance_changed"));
    }
    if spendable < stake.amount {
        return Err(Refusal::new(
            StatusCode::PAYMENT_REQUIRED,
            "insufficient_beans",
        ));
    }
    if shown.available < stake.amount {
        return Err(busy!("pending_credit"));
    }
    // The draw chains from the player's newest play of this game; admission
    // re-checks that it is still the newest, else the draw runs once more.
    let mut attempts = 0;
    let (job, balance) = loop {
        attempts += 1;
        let newest = engine.pending(user, |p| p.game == G::ID);
        let chained = newest.as_ref().map(|p| p.record);
        // With nothing pending, the newest committed receipt, read after the
        // book: a play leaves the book only once memory holds its receipt.
        let previous = match newest {
            Some(play) => Some(play.receipt.clone()),
            None => memory::solo_view(pool, user, G::ID, None)
                .map_or_else(|_| shown.latest.clone(), |now| now.latest)
                .map(|r| r.receipt),
        };
        let drawn = draw::<G>(
            &play,
            stake.amount,
            previous.as_deref(),
            request.request,
            reveal.as_ref(),
        )?;
        let (detail, delta, won) = drawn;
        let receipt = Arc::new(bean_ledger::receipt(G::ID, Some(&detail)));
        let effect = memory::PendingEffect {
            delta,
            bonus: 0,
            played: 1,
            won: i32::from(won),
            stake: 0,
        };
        let mut accepted: Option<Arc<Play>> = None;
        // The stake is checked against the spendable beans again inside the
        // authority's critical section, together with the enqueue.
        let admitted = memory::accept_effect(
            pool,
            user,
            record,
            effect,
            stake.amount,
            stake.all_in.map(memory::ExpectedBalance::Spendable),
            None,
            || {
                let mut book = engine.book.lock().unwrap_or_else(|e| e.into_inner());
                let newest = book
                    .get(&user)
                    .and_then(|plays| plays.iter().rev().find(|p| p.game == G::ID))
                    .map(|p| p.record);
                if newest != chained {
                    return Err(sqlx::Error::Protocol(PREVIOUS_MOVED.into()));
                }
                let permit = engine.jobs[crate::db_writer::wallet_writer_index(user)]
                    .try_reserve()
                    .map_err(|_| sqlx::Error::Protocol(QUEUE_FULL.into()))?;
                if reveal.is_some() {
                    if engine.offers.get(&offer_key).is_none() {
                        return Err(sqlx::Error::Protocol(OFFER_UNAVAILABLE.into()));
                    }
                    engine.offers.remove(&offer_key);
                }
                let job = Arc::new(Play {
                    owner: user,
                    record,
                    game: G::ID,
                    detail,
                    receipt,
                    delta,
                    won,
                    balance: AtomicI64::new(shown.balance.saturating_add(delta)),
                    claimed: claim.armed,
                });
                accepted = Some(job.clone());
                book.entry(user).or_default().push(job.clone());
                engine.drain.accepted();
                permit.send(job);
                Ok(())
            },
        );
        match admitted {
            Ok(balance) => match accepted {
                Some(job) => break (job, balance),
                None => {
                    // The same request was accepted concurrently: answer with that play.
                    let found = engine
                        .pending(user, |p| p.record == record)
                        .ok_or_else(Refusal::unavailable)?;
                    let balance = found.balance.load(Ordering::Acquire);
                    return replay(&found.receipt, None, balance, Some(spendable));
                }
            },
            Err(sqlx::Error::Protocol(code)) if code == PREVIOUS_MOVED && attempts < 2 => continue,
            Err(sqlx::Error::Protocol(code)) if code == PREVIOUS_MOVED => {
                return Err(busy!("previous_play_changed"))
            }
            Err(sqlx::Error::Protocol(code)) if code == OFFER_UNAVAILABLE => {
                return Err(invalid_offer())
            }
            Err(error) => return Err(db(error)),
        }
    };
    job.balance.store(balance, Ordering::Release);
    // Acceptance moved the claim to the job; the writer releases it.
    claim.armed = false;
    let available = memory::solo_view(pool, user, G::ID, None)
        .map_or(spendable - stake.amount, |v| v.spendable());
    Ok(wire::<G>(
        user,
        &job.receipt,
        None,
        balance,
        Some(available),
    ))
}

/// Local multi-backend development only, right after this backend took its
/// exclusive claim: refresh a memory wallet another backend has moved.
async fn local_check(pool: &PgPool, user: Uuid) -> Result<(), Refusal> {
    let sql: Option<i64> = sqlx::query_scalar("SELECT balance FROM wallets WHERE user_id=$1")
        .bind(user)
        .fetch_optional(pool)
        .await
        .map_err(db)?;
    if let Some(sql) = sql {
        memory::solo_local_matches(pool, user, sql);
    }
    Ok(())
}

/// A committed play memory no longer holds (it keeps only each game's newest
/// receipts) and, beside it, its follow-up credit row if one was posted.
struct StoredPlay {
    receipt: Value,
    follow_up: Option<Value>,
}

/// One read by the ledger's unique keys: the play row by its record id and
/// the follow-up credit by its key (`casual_reward:<request_id>`), as receipts.
async fn ledger_play(
    pool: &PgPool,
    user: Uuid,
    record: Uuid,
    request: Uuid,
) -> Result<Option<StoredPlay>, Refusal> {
    let rows: Vec<(bool, Value)> = sqlx::query_as(
        "SELECT true, public.wallet_receipt(l) FROM public.wallet_play($1,$2) l \
         UNION ALL SELECT false, public.wallet_receipt(l) FROM public.wallet_transfer($1,$3) l",
    )
    .bind(user)
    .bind(record)
    .bind(bean_ledger::transfer_key(
        bean_ledger::Reason::CasualReward,
        &request.to_string(),
    ))
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut play = None;
    let mut follow_up = None;
    for (is_play, receipt) in rows {
        if is_play {
            play = Some(receipt);
        } else {
            follow_up = Some(receipt);
        }
    }
    Ok(play.map(|receipt| StoredPlay { receipt, follow_up }))
}

pub(super) async fn profile<G: SoloGame>(state: AppState, user: Uuid) -> axum::response::Response {
    super::respond(profile_on::<G>(&state.pool, user).await)
}

async fn profile_on<G: SoloGame>(pool: &PgPool, user: Uuid) -> Result<Value, Refusal> {
    let engine = engine(pool);
    let shown = view(pool, user, G::ID, None).await?;
    let available = shown.spendable();
    let latest = match engine.pending(user, |p| p.game == G::ID) {
        Some(play) => Some(wire::<G>(
            user,
            &play.receipt,
            None,
            play.balance.load(Ordering::Acquire),
            Some(available),
        )),
        None => shown
            .latest
            .as_ref()
            .map(|row| wire::<G>(user, &row.receipt, None, shown.balance, Some(available))),
    };
    let mut profile = G::profile();
    profile["owner"] = json!(user);
    profile["balance"] = json!(shown.balance);
    profile["available_balance"] = json!(available);
    profile["latest"] = json!(latest);
    Ok(profile)
}

pub(super) async fn receipt<G: SoloGame>(
    state: AppState,
    user: Uuid,
    body: Bytes,
) -> axum::response::Response {
    let result = envelope(&body, G::ID).and_then(|request| {
        if request.owner == user {
            Ok(request.request)
        } else {
            Err(Refusal::conflict(G::OWNER_CHANGED))
        }
    });
    match result {
        Ok(request) => super::respond(receipt_on::<G>(&state.pool, user, request).await),
        Err(refusal) => super::respond(Err(refusal)),
    }
}

/// One request's receipt: pending, kept in memory, or (rarely) the ledger.
async fn receipt_on<G: SoloGame>(
    pool: &PgPool,
    user: Uuid,
    request: Uuid,
) -> Result<Value, Refusal> {
    let record = G::record_id(user, request);
    let engine = engine(pool);
    let shown = view(pool, user, G::ID, Some(record)).await?;
    let available = Some(shown.spendable());
    if let Some(play) = engine.pending(user, |p| p.record == record) {
        let balance = play.balance.load(Ordering::Acquire);
        return Ok(wire::<G>(user, &play.receipt, None, balance, available));
    }
    if let Some(receipt) = kept_receipt(&shown, request) {
        let follow_up = shown.follow_up.as_deref();
        return Ok(wire::<G>(
            user,
            &receipt,
            follow_up,
            shown.balance,
            available,
        ));
    }
    // Older than memory keeps.
    match ledger_play(pool, user, record, request).await? {
        Some(stored) if stored.receipt["game"] == G::ID => Ok(wire::<G>(
            user,
            &stored.receipt,
            stored.follow_up.as_ref(),
            shown.balance,
            available,
        )),
        _ => Err(Refusal::new(StatusCode::NOT_FOUND, G::NOT_FOUND)),
    }
}

pub(super) async fn complete<G: SoloGame>(
    state: AppState,
    user: Uuid,
    body: Bytes,
) -> axum::response::Response {
    super::respond(complete_on::<G>(&state.pool, user, &body).await)
}

/// A follow-up credit on a durable play: one fenced business transaction,
/// idempotent on `casual_reward:<request_id>`. Rare (one per solved board),
/// so it keeps the ordinary SQL transfer path and its wallet refresh.
async fn complete_on<G: SoloGame>(
    pool: &PgPool,
    user: Uuid,
    body: &[u8],
) -> Result<Value, Refusal> {
    let request = envelope(body, G::ID)?;
    if request.owner != user {
        return Err(Refusal::conflict(G::OWNER_CHANGED));
    }
    let record = G::record_id(user, request.request);
    let engine = engine(pool);
    if engine.pending(user, |p| p.record == record).is_some() {
        // The entry still awaits its durable receipt.
        return Err(busy!("entry_pending"));
    }
    let shown = view(pool, user, G::ID, Some(record)).await?;
    let (entry, follow_up) = match kept_receipt(&shown, request.request) {
        Some(receipt) => (receipt, shown.follow_up.as_deref().cloned()),
        None => match ledger_play(pool, user, record, request.request).await? {
            Some(stored) => (Arc::new(stored.receipt), stored.follow_up),
            None => return Err(Refusal::new(StatusCode::NOT_FOUND, G::NOT_FOUND)),
        },
    };
    if entry["game"] != G::ID {
        return Err(Refusal::conflict(G::REQUEST_CONFLICT));
    }
    // Already credited: answer with the stored reward, never post again.
    if let Some(follow_up) = &follow_up {
        return Ok(wire::<G>(
            user,
            &entry,
            Some(follow_up),
            shown.balance,
            None,
        ));
    }
    let (amount, reward) = G::follow_up(&entry, request.rest)?;
    use bean_ledger::{Amount, Leg, Reason, Transfer};
    // The reward row's receipt is rebuilt from its delta, its entry (ref_id)
    // and its reason (`public.wallet_receipt`).
    let reason = if reward["jackpot"] == true {
        Reason::CasualJackpot
    } else {
        Reason::CasualReward
    };
    let leg = Leg {
        game: Some(G::ID),
        ..Leg::new(user, reason, request.request, Amount::Credit(amount)).source(record)
    };
    let fence = memory::mutation(pool, [user]);
    let mut tx = pool.begin().await.map_err(db)?;
    let credited = bean_ledger::credit(&mut tx, &Transfer::one(leg))
        .await
        .map_err(|error| db(error.into()))?;
    let receipt = credited.of(user).map_err(db)?;
    tx.commit().await.map_err(db)?;
    if credited.applied() {
        bean_ledger::project_external_credit(user, receipt.delta);
    }
    // Refreshes the wallet and its receipts from the committed rows.
    drop(fence);
    let follow_up = json!({ "reward": reward });
    Ok(wire::<G>(
        user,
        &entry,
        Some(&follow_up),
        receipt.balance_after,
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solo::{casual::Puzzle2048, claw::Claw};

    #[test]
    fn wire_keeps_claw_prize_until_reveal_and_2048_followup_separate_from_entry() {
        let owner = Uuid::from_u128(1);
        let request = Uuid::from_u128(2);
        let mut grab = json!({"aim":{"x":0.0,"z":0.0},"caught":0,"catch_percent":25,
            "ready_at_ms":i64::MAX,"jackpot":false,"payout":8,"attempts":1,
            "collection":[1,0,0],"fairness":{"proof":"value"},"request_id":request});
        let pending = wire::<Claw>(owner, &grab, None, 108, Some(108));
        assert_eq!(pending["completed"], false);
        assert_eq!(pending["balance"], 100);
        assert!(pending.get("fairness").is_none());
        grab["ready_at_ms"] = json!(0);
        let completed = wire::<Claw>(owner, &grab, None, 108, Some(108));
        assert_eq!(completed["fairness"], grab["fairness"]);
        assert_eq!(completed["available_balance"], 108);
        let entry = json!({"request_id":request,"reward":null,"seed":123,"cost":1});
        let credit = json!({"reward":{"beans":8}});
        let answer = wire::<Puzzle2048>(owner, &entry, Some(&credit), 108, None);
        assert_eq!(answer["reward"], credit["reward"]);
        assert!(entry["reward"].is_null());
    }
}
