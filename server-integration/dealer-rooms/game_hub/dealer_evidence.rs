//! The signed evidence chain of a dealer-room round
//! (`draw_games::room_evidence`), kept apart from the game history: a signed
//! acceptance for every accepted wager revision, the roster locked when
//! betting closes, and the settlement or void that ends the round. A game
//! opts in with [`AuditedRoom`] and forwards its [`DealerRoom`] hooks here.
use super::dealer::{DealerRoom, DealerRound, DealerSettlement, DealerState};
use super::Checkpoint;
use crate::app_state::AppState;
use crate::auth::middleware::AuthUser;
use crate::db_writer::{PgConnection, PgPool, WriteKeys};
use crate::draw_fairness::sign_evidence;
use crate::game_checkpoint::{Settlement, STALE_WRITER};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use draw_games::evidence::SignedEvidence;
use draw_games::room_evidence::{
    self as rules, Acceptance, Audit, Game, Roster, Terminal, WalletUnit,
};
use futures::future::BoxFuture;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::Arc;
use uuid::Uuid;

/// A dealer room whose rounds carry the signed evidence chain.
pub(crate) trait AuditedRoom: DealerRoom {
    /// The kinds, wager and outcome the evidence signs.
    type Rules: Game;
    fn audit(extra: &Self::Extra) -> &RoundAudit;
    fn audit_mut(extra: &mut Self::Extra) -> &mut RoundAudit;
    /// The open round's draw commitment.
    fn committed(extra: &Self::Extra) -> &str;
    /// The wager as its acceptance signs it.
    fn signed_wager(wager: &Self::Wager) -> <Self::Rules as Game>::Wager;
}

type TerminalOf<R> = Terminal<<<R as AuditedRoom>::Rules as Game>::Outcome>;

/// One round's evidence in the room checkpoint.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct RoundAudit {
    /// Each bettor's latest signed acceptance, a cancellation included.
    pub(crate) receipts: BTreeMap<Uuid, SignedEvidence>,
    pub(crate) roster: Option<SignedEvidence>,
    pub(crate) terminal: Option<SignedEvidence>,
}

impl RoundAudit {
    /// The settled round's evidence, with `bettor`'s own acceptance.
    pub(crate) fn proof(&self, bettor: Option<Uuid>) -> Option<Audit> {
        Some(Audit {
            roster: self.roster.clone()?,
            beacon: None,
            terminal: self.terminal.clone()?,
            acceptance: bettor.and_then(|uid| self.receipts.get(&uid).cloned()),
        })
    }
}

enum Entry {
    Acceptance {
        user_id: Uuid,
        revision: u64,
        signed: SignedEvidence,
    },
    Void {
        commitment: String,
        reason: &'static str,
    },
}

/// Evidence written in its checkpoint's transaction.
struct Journal<R> {
    round_id: Uuid,
    entry: Entry,
    room: PhantomData<fn() -> R>,
}

impl<R: AuditedRoom> Journal<R> {
    fn settlement(round_id: Uuid, entry: Entry) -> Settlement {
        Settlement::Dealer(Arc::new(Self {
            round_id,
            entry,
            room: PhantomData,
        }))
    }
}

impl<R: AuditedRoom> DealerSettlement for Journal<R> {
    fn settled_round_id(&self) -> Option<Uuid> {
        None
    }

    fn participants(&self) -> Vec<Uuid> {
        match &self.entry {
            Entry::Acceptance { user_id, .. } => vec![*user_id],
            Entry::Void { .. } => Vec::new(),
        }
    }

    fn bean_hand(&self) -> Option<&crate::card_settlement::HandRecord> {
        None
    }

    fn bonus_users(&self) -> Vec<Uuid> {
        Vec::new()
    }

    fn persist<'a>(
        &'a self,
        tx: &'a mut PgConnection,
        _code: &'a str,
    ) -> BoxFuture<'a, sqlx::Result<()>> {
        Box::pin(async move {
            match &self.entry {
                Entry::Acceptance {
                    user_id,
                    revision,
                    signed,
                } => {
                    let revision = i64::try_from(*revision).map_err(|_| {
                        sqlx::Error::Protocol("wager receipt revision overflow".into())
                    })?;
                    let inserted = sqlx::query(
                        "INSERT INTO dealer_wager_evidence(game,round_id,user_id,revision,receipt) \
                         SELECT $5,$1,$2,$3,$4 \
                         WHERE NOT EXISTS (SELECT 1 FROM dealer_round_evidence WHERE round_id=$1) \
                         ON CONFLICT(round_id,user_id,revision) DO NOTHING",
                    )
                    .bind(self.round_id)
                    .bind(user_id)
                    .bind(revision)
                    .bind(sqlx::types::Json(signed))
                    .bind(R::GAME)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                    if inserted == 0
                        && !sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM dealer_wager_evidence \
                             WHERE round_id=$1 AND user_id=$2 AND revision=$3 AND receipt=$4 \
                               AND game=$5)",
                        )
                        .bind(self.round_id)
                        .bind(user_id)
                        .bind(revision)
                        .bind(sqlx::types::Json(signed))
                        .bind(R::GAME)
                        .fetch_one(&mut *tx)
                        .await?
                    {
                        return Err(conflict());
                    }
                    Ok(())
                }
                Entry::Void { commitment, reason } => {
                    void_round::<R>(tx, self.round_id, commitment, reason).await
                }
            }
        })
    }
}

fn conflict() -> sqlx::Error {
    sqlx::Error::Protocol(STALE_WRITER.into())
}

fn public_key() -> sqlx::Result<String> {
    crate::draw_fairness::evidence_public_key()
        .ok_or_else(|| sqlx::Error::Protocol("draw evidence key unavailable".into()))
}

fn random_nonce() -> String {
    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);
    hex::encode(nonce)
}

async fn clock_ms(tx: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint")
        .fetch_one(tx)
        .await
}

/// [`DealerRoom::wager_evidence`]: sign `uid`'s accepted wager revision (a
/// cancellation signs no wager) and journal it with the wager's checkpoint.
pub(crate) fn wager_evidence<R: AuditedRoom>(
    state: &mut DealerState<R>,
    uid: Uuid,
    now: i64,
) -> Result<Option<Settlement>, String> {
    let revision = state.bet_revisions[&uid];
    let claim = Acceptance {
        kind: R::Rules::KINDS.acceptance.into(),
        round_id: state.round_id.to_string(),
        commitment: R::committed(&state.extra).into(),
        accepted_at_ms: now,
        revision,
        unit: if state.wallet_unit.beans() {
            WalletUnit::Beans
        } else {
            WalletUnit::Practice
        },
        nonce: random_nonce(),
        wager: state.bets.get(&uid).map(R::signed_wager),
        client_seed: state.player_seeds.get(&uid).cloned(),
    };
    let signed = sign_evidence(&claim)?;
    R::audit_mut(&mut state.extra)
        .receipts
        .insert(uid, signed.clone());
    Ok(Some(Journal::<R>::settlement(
        state.round_id,
        Entry::Acceptance {
            user_id: uid,
            revision,
            signed,
        },
    )))
}

/// [`DealerRoom::wager_ack`]: the bettor's own signed acceptance.
pub(crate) fn wager_ack<R: AuditedRoom>(state: &DealerState<R>, uid: Uuid, body: &mut Value) {
    if let Some(receipt) = R::audit(&state.extra).receipts.get(&uid) {
        body["wager_acceptance"] = json!(receipt);
    }
}

/// [`DealerRoom::void_evidence`]: a round that ends without a result leaves a
/// signed void once it has an accepted wager or a roster. A restart always
/// does: a roster may have locked after the last checkpoint.
pub(crate) fn void_evidence<R: AuditedRoom>(
    state: &DealerState<R>,
    reason: &'static str,
) -> Option<Settlement> {
    let audit = R::audit(&state.extra);
    let needs_void = state.result.is_none()
        && (reason == "server_restart"
            || !audit.receipts.is_empty()
            || audit.roster.is_some()
            || !state.bets.is_empty());
    needs_void.then(|| {
        Journal::<R>::settlement(
            state.round_id,
            Entry::Void {
                commitment: R::committed(&state.extra).into(),
                reason,
            },
        )
    })
}

/// [`DealerRoom::viewer_extra`]: the viewer's signed acceptance, and with it
/// the settled round's evidence in their payout proof.
pub(crate) fn viewer_evidence<R: AuditedRoom>(state: &DealerState<R>, uid: Uuid, out: &mut Value) {
    let audit = R::audit(&state.extra);
    out["wager_acceptance"] = json!(audit.receipts.get(&uid));
    if state.result.is_some() && state.bets.contains_key(&uid) {
        if let Some(proof) = audit.proof(Some(uid)) {
            out["result"]["fairness"]["audit"] = json!(proof);
        }
    }
}

/// [`DealerRoom::ready_to_settle`]: lock the due round's roster. Betting has
/// closed, and the same actor turn settles or voids the round, so a roster is
/// never visible while a wager can still change. `false` leaves the round due.
pub(crate) async fn ready_to_settle<R: AuditedRoom>(
    pool: &PgPool,
    code: &str,
    state: &mut DealerState<R>,
    checkpoint: &mut Checkpoint,
) -> bool {
    match lock::<R>(pool, code, state, checkpoint).await {
        Ok(ready) => ready,
        Err(sqlx::Error::Protocol(ref message)) if message == STALE_WRITER => {
            checkpoint.fence();
            false
        }
        Err(error) => {
            tracing::warn!(game = R::GAME, round_id=%state.round_id, %error, "dealer_roster_write_pending");
            false
        }
    }
}

async fn lock<R: AuditedRoom>(
    pool: &PgPool,
    code: &str,
    state: &mut DealerState<R>,
    checkpoint: &mut Checkpoint,
) -> sqlx::Result<bool> {
    if R::audit(&state.extra).roster.is_some() {
        return Ok(true);
    }
    if !checkpoint.await_durable().await {
        return Ok(false);
    }
    let audit = R::audit(&state.extra);
    let Some(mut receipts) = state
        .bets
        .keys()
        .map(|uid| {
            audit
                .receipts
                .get(uid)
                .map(rules::evidence_hash::<R::Rules>)
        })
        .collect::<Option<Vec<_>>>()
    else {
        // Such a round can never be rostered: it settles nothing and is voided.
        tracing::error!(game = R::GAME, round_id=%state.round_id, "dealer_wager_without_receipt");
        return Ok(true);
    };
    receipts.sort_unstable();
    // A roster never locks before a wager revision it follows was accepted,
    // whatever the database clock reads.
    let key = public_key()?;
    let mut accepted_until_ms = i64::MIN;
    for receipt in audit.receipts.values() {
        let claim =
            rules::verify_acceptance::<R::Rules>(receipt, &key).map_err(sqlx::Error::Protocol)?;
        accepted_until_ms = accepted_until_ms.max(claim.accepted_at_ms);
    }
    let roster = lock_roster::<R>(
        pool,
        code,
        state.round_id,
        checkpoint.accepted_revision(),
        R::committed(&state.extra),
        accepted_until_ms,
        &receipts,
        &state.settled_player_seeds(),
    )
    .await?;
    R::audit_mut(&mut state.extra).roster = Some(roster);
    state.revision += 1;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn lock_roster<R: AuditedRoom>(
    pool: &PgPool,
    code: &str,
    round_id: Uuid,
    checkpoint_revision: u64,
    commitment: &str,
    accepted_until_ms: i64,
    active_receipts: &[String],
    player_seeds: &[String],
) -> sqlx::Result<SignedEvidence> {
    let kind = R::Rules::KINDS.roster;
    let mut tx = pool.begin_keyed(WriteKeys::room(R::GAME, code)).await?;
    let round_key = round_id.to_string();
    let expected = i64::try_from(checkpoint_revision).map_err(|_| conflict())?;
    // All checkpoint updates acquire this row before writing signed evidence.
    let authoritative = sqlx::query_scalar::<_, i64>(
        "SELECT revision FROM game_room_checkpoints \
         WHERE game=$3 AND code=$1 AND state->>'round_id'=$2 AND state->>'result' IS NULL FOR UPDATE",
    )
    .bind(code)
    .bind(&round_key)
    .bind(R::GAME)
    .fetch_optional(&mut *tx)
    .await?;
    if authoritative != Some(expected) {
        return Err(conflict());
    }
    let prior = sqlx::query_as::<_, (Option<sqlx::types::Json<SignedEvidence>>, bool)>(
        "SELECT roster,terminal IS NOT NULL FROM dealer_round_evidence \
         WHERE round_id=$1 AND game=$2 FOR UPDATE",
    )
    .bind(round_id)
    .bind(R::GAME)
    .fetch_optional(&mut *tx)
    .await?;
    let signed = if let Some((roster, ended)) = prior {
        if ended {
            return Err(conflict());
        }
        roster.ok_or_else(conflict)?.0
    } else {
        let locked_at_ms = clock_ms(&mut tx).await?.max(accepted_until_ms);
        let roster = Roster {
            kind: kind.into(),
            round_id: round_id.to_string(),
            commitment: commitment.into(),
            locked_at_ms,
            beacon_round: None,
            active_receipts: active_receipts.to_vec(),
            player_seeds: player_seeds.to_vec(),
        };
        let signed = sign_evidence(&roster).map_err(sqlx::Error::Protocol)?;
        sqlx::query("INSERT INTO dealer_round_evidence(game,round_id,roster) VALUES ($3,$1,$2)")
            .bind(round_id)
            .bind(sqlx::types::Json(&signed))
            .bind(R::GAME)
            .execute(&mut *tx)
            .await?;
        signed
    };
    let claim: Roster = signed.verify(&public_key()?).map_err(|_| conflict())?;
    if claim.kind != kind
        || claim.round_id != round_key
        || claim.commitment != commitment
        || claim.active_receipts != active_receipts
        || claim.player_seeds != player_seeds
        || claim.beacon_round.is_some()
    {
        return Err(conflict());
    }
    tx.commit().await?;
    Ok(signed)
}

/// The settlement of `outcome`, drawn under the round's locked roster. The
/// roster is stamped after the settling tick's `now` was read, and a
/// settlement is never recorded before its roster lock, or the public
/// verifier rejects it.
pub(crate) fn settlement<G: Game>(
    round_id: Uuid,
    commitment: &str,
    roster: &SignedEvidence,
    locked_at_ms: i64,
    now: i64,
    outcome: G::Outcome,
) -> Terminal<G::Outcome> {
    Terminal {
        kind: G::KINDS.settlement.into(),
        round_id: round_id.to_string(),
        commitment: commitment.into(),
        recorded_at_ms: now.max(locked_at_ms),
        reason: None,
        roster_hash: Some(rules::evidence_hash::<G>(roster)),
        outcome: Some(outcome),
    }
}

async fn void_round<R: AuditedRoom>(
    tx: &mut PgConnection,
    round_id: Uuid,
    commitment: &str,
    reason: &str,
) -> sqlx::Result<()> {
    let (roster, terminal) = sqlx::query_as::<
        _,
        (
            Option<sqlx::types::Json<SignedEvidence>>,
            Option<sqlx::types::Json<SignedEvidence>>,
        ),
    >(
        "SELECT roster,terminal FROM dealer_round_evidence \
         WHERE round_id=$1 AND game=$2 FOR UPDATE",
    )
    .bind(round_id)
    .bind(R::GAME)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or_default();
    let roster_hash = roster
        .as_ref()
        .map(|roster| rules::evidence_hash::<R::Rules>(&roster.0));
    let now = clock_ms(tx).await?;
    let recorded_at_ms = if let Some(roster) = roster {
        let claim: Roster = roster
            .0
            .verify(&public_key()?)
            .map_err(sqlx::Error::Protocol)?;
        now.max(claim.locked_at_ms)
    } else {
        now
    };
    let mut claim: TerminalOf<R> = Terminal {
        kind: R::Rules::KINDS.void.into(),
        round_id: round_id.to_string(),
        commitment: commitment.into(),
        recorded_at_ms,
        reason: Some(reason.into()),
        roster_hash,
        outcome: None,
    };
    if let Some(terminal) = terminal {
        // A checkpoint retry can follow a successfully committed write whose
        // acknowledgement was lost. Reuse the original signed time.
        let stored: TerminalOf<R> = terminal.0.verify(&public_key()?).map_err(|_| conflict())?;
        claim.recorded_at_ms = stored.recorded_at_ms;
        if stored != claim {
            return Err(conflict());
        }
        return Ok(());
    }
    let signed = sign_evidence(&claim).map_err(sqlx::Error::Protocol)?;
    let written = sqlx::query(
        "INSERT INTO dealer_round_evidence(game,round_id,terminal) VALUES($3,$1,$2) \
         ON CONFLICT(round_id) DO UPDATE SET terminal=excluded.terminal \
         WHERE dealer_round_evidence.terminal IS NULL AND dealer_round_evidence.game=$3",
    )
    .bind(round_id)
    .bind(sqlx::types::Json(signed))
    .bind(R::GAME)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if written != 1 {
        return Err(conflict());
    }
    Ok(())
}

/// [`DealerRoom::persist_round_evidence`]: the settled round's terminal and
/// its room-wide `proof`, in the settlement transaction.
pub(crate) async fn persist_settled<R: AuditedRoom>(
    tx: &mut PgConnection,
    round: &DealerRound<R>,
    audit: &RoundAudit,
    proof: Value,
) -> sqlx::Result<()> {
    // The signed roster and terminal already have dedicated columns.
    let (Some(roster), Some(terminal)) = (&audit.roster, &audit.terminal) else {
        return Err(sqlx::Error::Protocol(
            "settled round lacks its evidence".into(),
        ));
    };
    let persisted = sqlx::query(
        "UPDATE dealer_round_evidence SET terminal=$3,settled_proof=$4 \
         WHERE round_id=$1 AND roster=$2 AND terminal IS NULL AND game=$5",
    )
    .bind(round.round_id)
    .bind(sqlx::types::Json(roster))
    .bind(sqlx::types::Json(terminal))
    .bind(&proof)
    .bind(R::GAME)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if persisted != 1
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM dealer_round_evidence \
             WHERE round_id=$1 AND roster=$2 AND terminal=$3 AND settled_proof=$4 AND game=$5)",
        )
        .bind(round.round_id)
        .bind(sqlx::types::Json(roster))
        .bind(sqlx::types::Json(terminal))
        .bind(&proof)
        .bind(R::GAME)
        .fetch_one(tx)
        .await?
    {
        return Err(conflict());
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct RoundQuery {
    round_id: Uuid,
    revision: Option<i64>,
}

/// A participant recovers their latest revision after disconnect or closure.
/// Draw material can be exported without the private wager receipt.
pub(crate) async fn round_proof<R: AuditedRoom>(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<RoundQuery>,
) -> Response {
    let kinds = &R::Rules::KINDS;
    let result = sqlx::query_as::<_, (Value, Option<Value>, Option<Value>, Option<Value>)>(
        "SELECT wager.receipt, evidence.roster, evidence.terminal, \
                public.dealer_draw_proof(evidence.settled_proof, evidence.roster, evidence.terminal) \
         FROM dealer_wager_evidence wager \
         LEFT JOIN dealer_round_evidence evidence USING(round_id,game) \
         WHERE wager.round_id=$1 AND wager.user_id=$2 AND ($3::bigint IS NULL OR wager.revision=$3) \
           AND wager.game=$4 \
         ORDER BY wager.revision DESC LIMIT 1",
    )
    .bind(query.round_id)
    .bind(auth.user_id)
    .bind(query.revision)
    .bind(R::GAME)
    .fetch_optional(&state.pool)
    .await;
    match result {
        Ok(Some((receipt, roster, terminal, proof))) => {
            let proof = proof.or_else(|| {
                terminal.as_ref().map(|terminal| {
                    json!({
                        "kind": kinds.void, "round_id": query.round_id,
                        "roster": roster, "terminal": terminal
                    })
                })
            });
            (
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "kind": kinds.recovery, "acceptance": receipt, "roster": roster, "proof": proof
                })),
            )
                .into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(game = R::GAME, %error, "dealer_evidence_lookup_failed");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
