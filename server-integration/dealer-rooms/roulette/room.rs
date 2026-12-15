use crate::db_writer::{PgConnection, PgPool};
use crate::draw_fairness::sign_evidence;
use crate::game_checkpoint::Settlement;
use crate::game_hub::dealer::{DealerOptions, DealerRoom, DealerRound, DealerTable, RoundState};
use crate::game_hub::dealer_evidence::{self as evidence, AuditedRoom, RoundAudit};
use crate::game_hub::{dealer_bots, Checkpoint, Hub};
use draw_games::proof::{commit, dealer_client_seed, Reveal};
use draw_games::roulette::{self, Selection, Wager, ROOM_GAME};
use rand::{rngs::OsRng, seq::SliceRandom, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;
use uuid::Uuid;

const BET_MS: i64 = 10_000;
const RESULT_MS: i64 = 7_000;
const HISTORY: usize = 20;
const MIN_STAKE: i64 = 1;

pub struct RouletteRoom;

/// Kept only in the room checkpoint until settlement. Views select the public
/// commitment explicitly, never serialize this pending reveal.
#[derive(Clone, Serialize, Deserialize)]
pub struct Draw {
    reveal: Reveal,
    audit: RoundAudit,
}

/// The release archive has to match the checkpoint after its SQL upgrade
/// (schema 0306).
pub(crate) fn project_checkpoint_upgrade(checkpoint: &mut Value) {
    if let Some(state) = checkpoint.as_object_mut() {
        state
            .entry("audit")
            .or_insert_with(|| json!(RoundAudit::default()));
    }
}

/// What a settled round keeps for its receipts: the room-wide draw proof and
/// the round's signed evidence.
pub struct Proof {
    fairness: Value,
    audit: RoundAudit,
}

type State = RoundState<Vec<Wager>, u8, Draw>;
type Round = DealerRound<RouletteRoom>;

fn new_draw(round_id: Uuid) -> Draw {
    let mut seed = [0; 32];
    OsRng.fill_bytes(&mut seed);
    let server_seed = hex::encode(seed);
    Draw {
        reveal: Reveal {
            commitment: commit(ROOM_GAME, &round_id.to_string(), &server_seed)
                .expect("roulette room UUID and random seed are valid"),
            server_seed,
            client_seed: String::new(),
        },
        audit: RoundAudit::default(),
    }
}

/// Draws the pocket under the locked roster and signs the settlement.
fn settled_number(state: &mut State, seeds: &[String], now: i64) -> Result<(u8, Reveal), String> {
    let public_key =
        crate::draw_fairness::evidence_public_key().ok_or("draw evidence key unavailable")?;
    let roster = state
        .extra
        .audit
        .roster
        .as_ref()
        .ok_or("missing roulette roster")?;
    let mut reveal = state.extra.reveal.clone();
    reveal.client_seed = dealer_client_seed(ROOM_GAME, seeds)?;
    let (number, locked_at_ms) =
        roulette::room_number_audited(&reveal, roster, &public_key, seeds)?;
    let terminal = sign_evidence(&evidence::settlement::<roulette::Room>(
        state.round_id,
        &reveal.commitment.commitment,
        roster,
        locked_at_ms,
        now,
        number,
    ))?;
    state.extra.audit.terminal = Some(terminal);
    Ok((number, reveal))
}

fn deal_bot_bets(state: &mut State, now: i64) {
    state.deal_bot_bets_with(now, state.deadline_ms, |bot| {
        let selection = [
            Selection::Red {},
            Selection::Black {},
            Selection::Odd {},
            Selection::Even {},
            Selection::Low {},
            Selection::High {},
        ]
        .choose(&mut OsRng)
        .expect("roulette has outside selections")
        .clone();
        Some(vec![Wager {
            selection,
            amount: dealer_bots::stake(MIN_STAKE, 50, bot.chips),
        }])
    });
}

impl DealerRoom for RouletteRoom {
    const GAME: &'static str = "roulette";
    const CATALOG: i16 = crate::game_catalog::ROULETTE;
    const MAX_MEMBERS: usize = 8;
    const MIN_STAKE: i64 = MIN_STAKE;
    const MAX_STAKE: i64 = roulette::MAX_BET;
    const BET_LOCK_MS: i64 = 0;
    const CLOSE_WHEN_ALL_BET: bool = false;
    const DURABLE_ROUND: bool = true;
    const PLAYER_SEEDS: bool = true;
    const SHOW_MEMBER_WAGERS: bool = false;
    const WAGER_FIELD: &'static str = "bet";
    const PRIVATE_FIELDS: &'static [&'static str] = &[
        "balance",
        "available",
        "bet",
        "bet_revision",
        "delta",
        "wager_acceptance",
    ];

    type Wager = Vec<Wager>;
    type Outcome = u8;
    type Extra = Draw;
    type Proof = Proof;

    fn hub() -> &'static Hub<DealerTable<Self>> {
        static HUB: OnceLock<Hub<DealerTable<RouletteRoom>>> = OnceLock::new();
        HUB.get_or_init(Hub::default)
    }

    fn new_state(now: i64, bots: usize, options: &DealerOptions) -> State {
        let round_id = Uuid::now_v7();
        let mut state = State::new_round(
            round_id,
            now,
            BET_MS,
            dealer_bots::roster(bots),
            options.beans,
            new_draw(round_id),
        );
        deal_bot_bets(&mut state, now);
        state
    }

    fn reopen(state: &mut State, now: i64) {
        state.next_round(now, BET_MS);
        state.extra = new_draw(state.round_id);
        deal_bot_bets(state, now);
    }

    fn wager_evidence(
        state: &mut State,
        uid: Uuid,
        now: i64,
    ) -> Result<Option<Settlement>, String> {
        evidence::wager_evidence::<Self>(state, uid, now)
    }

    fn wager_ack(state: &State, uid: Uuid, body: &mut Value) {
        evidence::wager_ack::<Self>(state, uid, body);
    }

    fn void_evidence(
        state: &State,
        reason: &'static str,
        _now: i64,
    ) -> Result<Option<Settlement>, String> {
        Ok(evidence::void_evidence::<Self>(state, reason))
    }

    fn valid_stake(wager: &Vec<Wager>) -> Option<i64> {
        roulette::stake(wager)
    }

    fn commitment(state: &State) -> Option<&str> {
        Some(&state.extra.reveal.commitment.commitment)
    }

    /// Betting closes at the deadline with no lock window: a wager is only
    /// admitted before it and the roster only locks once it has passed.
    async fn ready_to_settle(
        pool: &PgPool,
        code: &str,
        state: &mut State,
        _now: i64,
        checkpoint: &mut Checkpoint,
    ) -> bool {
        evidence::ready_to_settle::<Self>(pool, code, state, checkpoint).await
    }

    fn settle(state: &mut State, now: i64) -> Option<Round> {
        if state.result.is_some() || now < state.deadline_ms {
            return None;
        }
        let seeds = state.settled_player_seeds();
        let (number, reveal) = match settled_number(state, &seeds, now) {
            Ok(drawn) => drawn,
            Err(error) => {
                tracing::error!(round_id=%state.round_id, %error, "roulette room draw invalid");
                return None;
            }
        };
        let fairness =
            json!({"kind":ROOM_GAME,"reveal":reveal,"player_seeds":seeds,"number":number});
        let bettors = state.settle_wagers(
            |wager| roulette::payout(wager, number) - Self::stake(wager),
            10,
        );
        state.add_history(
            json!({"round_no":state.round_no,"number":number,"fairness":fairness}),
            HISTORY,
        );
        state.result = Some(number);
        state.deadline_ms = now + RESULT_MS;
        let audit = state.extra.audit.clone();
        Some(state.settled(number, bettors, Proof { fairness, audit }))
    }

    async fn persist_round_evidence(conn: &mut PgConnection, round: &Round) -> sqlx::Result<()> {
        evidence::persist_settled::<Self>(
            conn,
            round,
            &round.proof.audit,
            round.proof.fairness.clone(),
        )
        .await
    }

    fn round_receipt(round: &Round) -> Value {
        json!({"number":round.result})
    }

    fn bettor_receipt(round: &Round, uid: Uuid, wager: &Vec<Wager>, delta: i64) -> Value {
        let stake = Self::stake(wager);
        let mut fairness = payout_proof(round.proof.fairness.clone(), wager, delta);
        fairness["audit"] = json!(round.proof.audit.proof(Some(uid)));
        json!({"wagers":wager,"bet":stake,"payout":stake+delta,"fairness":fairness})
    }

    fn public_fields(code: &str, state: &State, now: i64) -> Value {
        json!({
            "code":code,"round_id":state.round_id,"round_no":state.round_no,"unit":state.wallet_unit,
            "phase":if state.result.is_some(){"result"}else{"betting"},
            "deadline_ms":state.deadline_ms,"server_now_ms":now,
            "bet_close_ms":state.result.is_none().then_some(state.deadline_ms),
            "fairness_roster":state.extra.audit.roster,
            "fairness_commitment":state.extra.reveal.commitment,
            "min_stake":MIN_STAKE,"max_stake":Self::max_stake(state.wallet_unit)
        })
    }

    fn shown_result(state: &State, number: &u8, settled: Option<(&Vec<Wager>, i64)>) -> Value {
        let proof = state.history.rows.back().map(|row| row["fairness"].clone());
        let fairness = proof.map(|proof| {
            let mut proof = match settled {
                Some((wager, delta)) => payout_proof(proof, wager, delta),
                None => proof,
            };
            // The common game view cannot identify the viewer here. The wire
            // sends their receipt separately, and the ledger attaches it by uid.
            if let Some(audit) = state.extra.audit.proof(None) {
                proof["audit"] = json!(audit);
            }
            proof
        });
        json!({"number":number,"fairness":fairness})
    }

    fn viewer_extra(state: &State, uid: Uuid, out: &mut Value) {
        evidence::viewer_evidence::<Self>(state, uid, out);
    }
}

impl AuditedRoom for RouletteRoom {
    type Rules = roulette::Room;
    fn audit(extra: &Draw) -> &RoundAudit {
        &extra.audit
    }
    fn audit_mut(extra: &mut Draw) -> &mut RoundAudit {
        &mut extra.audit
    }
    fn committed(extra: &Draw) -> &str {
        &extra.reveal.commitment.commitment
    }
    fn signed_wager(wager: &Vec<Wager>) -> Vec<Wager> {
        wager.clone()
    }
}

fn payout_proof(mut proof: Value, wager: &[Wager], delta: i64) -> Value {
    let stake = roulette::stake(wager).expect("settled roulette wager is valid");
    proof["wagers"] = json!(wager);
    proof["stake"] = json!(stake);
    proof["payout"] = json!(stake + delta);
    proof["delta"] = json!(delta);
    proof
}
