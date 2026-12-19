use crate::db_writer::{PgConnection, PgPool};
use crate::draw_fairness::sign_evidence;
use crate::game_checkpoint::Settlement;
use crate::game_hub::dealer::{settled_proof, DealerOptions, DealerRoom, DealerRound, DealerTable};
use crate::game_hub::dealer_bots::{self, Bot};
use crate::game_hub::dealer_evidence::{self as evidence, AuditedRoom, RoundAudit};
use crate::game_hub::dealer_tip::{Dealer, DealerCompany, TIP_HANDS};
use crate::game_hub::{Checkpoint, Hub};
use crate::sicbo::{Side, MAX_STAKE, MIN_STAKE};
use draw_games::evidence::SignedEvidence;
use draw_games::proof::{commit, Reveal};
use draw_games::sicbo::{self, Terminal};
use rand::{rngs::OsRng, Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const BET_LOCK_MS: i64 = 1_000;
const BET_MS: i64 = 8_000 + BET_LOCK_MS;
// Match SicboTableView/useDiceRoll: reveal, then only the chip stages needed.
const REVEAL_MS: i64 = 2_800;
const COLLECT_MS: i64 = 480;
const PAYOUT_MS: i64 = 620;
/// Seats per room, humans and AI co-bettors together.
const MAX_MEMBERS: usize = 8;
/// Rolls the room keeps for the bead plate.
const HISTORY: usize = 100;
/// AI co-bettors stake a plausible 1–50, not the open player limit.
const BOT_MAX_STAKE: i64 = 50;

/// One player's whole wager for a round: one side (小/大/豹子) at a stake.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Wager {
    pub side: Side,
    pub stake: i64,
}
impl Wager {
    fn valid(self) -> bool {
        (MIN_STAKE..=MAX_STAKE).contains(&self.stake)
    }

    /// The rules payout (`draw_games::sicbo::delta`).
    fn delta(self, dice: [u8; 3]) -> i64 {
        draw_games::sicbo::delta(dice, self.side, self.stake)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Roll {
    pub dice: [u8; 3],
    pub total: u8,
    pub triple: bool,
}
impl Roll {
    fn new(dice: [u8; 3]) -> Self {
        Self {
            dice,
            total: dice.iter().sum(),
            triple: dice[0] == dice[1] && dice[1] == dice[2],
        }
    }
}

/// Kept only in the room checkpoint until settlement. Views select the public
/// commitment explicitly, never serialize this pending reveal.
fn new_fairness(round_id: Uuid) -> Reveal {
    let server_seed = random_seed();
    let commitment = commit("sicbo-room", &round_id.to_string(), &server_seed)
        .expect("generated room seed and UUID are valid commitment inputs");
    Reveal {
        commitment,
        server_seed,
        client_seed: String::new(),
    }
}

fn random_seed() -> String {
    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    hex::encode(seed)
}

pub type State = crate::game_hub::dealer::RoundState<Wager, Roll, SicboState>;

#[derive(Clone, Serialize, Deserialize)]
pub struct SicboState {
    fairness: Reveal,
    jackpots: BTreeSet<Uuid>,
    /// A settled bean round can prove its jackpot calculation.
    jackpot_provable: bool,
    /// The settled round's folded-in player seeds, sorted, for its proofs.
    round_seeds: Vec<String>,
    audit: RoundAudit,
    /// Who tipped, and the croupier keeping them company.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    company: BTreeMap<Uuid, DealerCompany>,
}

/// The release archive has to match the checkpoint after its SQL upgrade.
pub(crate) fn project_checkpoint_upgrade(checkpoint: &mut Value) {
    let Some(state) = checkpoint.as_object_mut() else {
        return;
    };
    if state.get("audit").is_none_or(Value::is_null) {
        state.insert("audit".into(), json!(RoundAudit::default()));
    }
    state.entry("jackpots").or_insert_with(|| json!([]));
    state
        .entry("jackpot_provable")
        .or_insert(Value::Bool(false));
    state.entry("round_seeds").or_insert_with(|| json!([]));
}

impl State {
    fn new(now: i64, bots: Vec<Bot>, beans: bool) -> Self {
        let round_id = Uuid::now_v7();
        let mut state = Self::new_round(
            round_id,
            now,
            BET_MS,
            bots,
            beans,
            SicboState {
                fairness: new_fairness(round_id),
                jackpots: BTreeSet::new(),
                jackpot_provable: false,
                round_seeds: Vec::new(),
                audit: RoundAudit::default(),
                company: BTreeMap::new(),
            },
        );
        state.deal_bot_bets(now);
        state
    }
    fn next(&mut self, now: i64) {
        self.next_round(now, BET_MS);
        self.extra.fairness = new_fairness(self.round_id);
        self.extra.jackpots.clear();
        self.extra.jackpot_provable = false;
        self.extra.round_seeds.clear();
        self.extra.audit = RoundAudit::default();
        self.extra.company.retain(|_, company| company.hands > 0);
        self.deal_bot_bets(now);
    }
    fn deal_bot_bets(&mut self, open: i64) {
        let close = self.bet_close_ms(BET_LOCK_MS);
        self.deal_bot_bets_with(open, close, |bot| {
            let side = if OsRng.gen_bool(0.5) {
                Side::Small
            } else {
                Side::Big
            };
            let stake = dealer_bots::stake(MIN_STAKE, BOT_MAX_STAKE, bot.chips);
            Some(Wager { side, stake }).filter(|w| w.valid())
        });
    }
}

/// What a settled round keeps for its receipts: the revealed draw, the
/// folded-in player seeds and the bean jackpot winners.
pub struct Proof {
    fairness: Reveal,
    player_seeds: Vec<String>,
    jackpots: BTreeSet<Uuid>,
    audit: RoundAudit,
    revisions: BTreeMap<Uuid, u64>,
    bettor_seeds: BTreeMap<Uuid, String>,
}

pub type Round = DealerRound<SicboRoom>;

/// 押大小 on the hub's dealer table.
pub struct SicboRoom;

fn settled_dice(
    state: &mut State,
    now: i64,
    public_key: &str,
    sign: impl FnOnce(&Terminal) -> Result<SignedEvidence, String>,
) -> Result<[u8; 3], String> {
    let audit = &mut state.extra.audit;
    if state.bets.keys().any(|uid| {
        !audit.receipts.contains_key(uid) || !matches!(state.bet_revisions.get(uid), Some(1..))
    }) {
        return Err("missing Sic Bo wager revision or receipt".into());
    }
    let roster = audit.roster.as_ref().ok_or("missing Sic Bo roster")?;
    let reveal = &mut state.extra.fairness;
    reveal.client_seed = sicbo::roster_client_seed(&state.extra.round_seeds)?;
    let dice = sicbo::draw_audited(reveal, roster, None, public_key, &state.extra.round_seeds)?;
    let locked_at_ms = roster.verify::<sicbo::Roster>(public_key)?.locked_at_ms;
    audit.terminal = Some(sign(&evidence::settlement::<sicbo::Room>(
        state.round_id,
        &reveal.commitment.commitment,
        roster,
        locked_at_ms,
        now,
        dice,
    ))?);
    Ok(dice)
}

fn settle_round(
    state: &mut State,
    now: i64,
    public_key: &str,
    sign: impl FnOnce(&Terminal) -> Result<SignedEvidence, String>,
) -> Option<Round> {
    if state.result.is_some() || now < state.deadline_ms {
        return None;
    }
    let dice = match settled_dice(state, now, public_key, sign) {
        Ok(dice) => dice,
        Err(error) => {
            tracing::error!(round_id=%state.round_id, %error, "sicbo room proof invalid");
            return None;
        }
    };
    let result = Roll::new(dice);
    let bettors = state.settle_wagers(|wager| wager.delta(dice), MIN_STAKE * 10);
    // Company lasts hands the tipper bet on, its last result included.
    for (uid, _, _) in &bettors {
        if let Some(company) = state.extra.company.get_mut(uid) {
            company.hands = company.hands.saturating_sub(1);
        }
    }
    // The jackpot is a bean prize; a points room has none.
    if state.wallet_unit.beans() {
        state.extra.jackpot_provable = true;
        for &(uid, _, delta) in &bettors {
            if let Some(seed) = state.player_seeds.get(&uid) {
                let bonus = draw_games::sicbo::jackpot(&state.extra.fairness, seed, delta > 0);
                if bonus > 0 {
                    state.extra.jackpots.insert(uid);
                }
            }
        }
    }
    // Keep personal acceptances on the live state for reconnects only.
    let audit = RoundAudit {
        roster: state.extra.audit.roster.clone(),
        terminal: state.extra.audit.terminal.clone(),
        ..RoundAudit::default()
    };
    let mut fairness = sicbo::draw_proof(&state.extra.fairness, dice, &state.extra.round_seeds);
    fairness["audit"] = json!(audit.proof(None));
    state.add_history(
        json!({"round_id":state.round_id,"round_no":state.round_no,
        "dice":dice,"total":result.total,"triple":result.triple,"fairness":fairness,
        "unit":state.wallet_unit}),
        HISTORY,
    );
    state.result = Some(result);
    state.deadline_ms = state.result_deadline(now, REVEAL_MS, COLLECT_MS, PAYOUT_MS);
    let proof = Proof {
        fairness: state.extra.fairness.clone(),
        player_seeds: state.extra.round_seeds.clone(),
        jackpots: state.extra.jackpots.clone(),
        audit,
        revisions: state.bet_revisions.clone(),
        bettor_seeds: state.player_seeds.clone(),
    };
    Some(state.settled(result, bettors, proof))
}

impl DealerRoom for SicboRoom {
    const SOLO_PRACTICE: bool = true;
    const GAME: &'static str = "sicbo";
    const CATALOG: i16 = crate::game_catalog::SICBO;
    const RECORD_DETAIL: Option<&'static str> = Some(
        "(SELECT d.details FROM game_records r
          CROSS JOIN LATERAL public.dealer_receipt('sicbo', r.record_id, r.user_id, r.detail) d
          WHERE r.user_id=$1 AND r.game=page.game AND r.record_id=page.record_id)",
    );
    const MAX_MEMBERS: usize = MAX_MEMBERS;
    const MIN_STAKE: i64 = MIN_STAKE;
    const MAX_STAKE: i64 = MAX_STAKE;
    const BEAN_MAX_STAKE: i64 = 100_000_000;
    const BET_LOCK_MS: i64 = BET_LOCK_MS;
    const PLAYER_SEEDS: bool = true;
    const DURABLE_ROUND: bool = true;
    const WAGER_FIELD: &'static str = "bet";
    const PRIVATE_FIELDS: &'static [&'static str] = &[
        "balance",
        "available",
        "bet",
        "bet_revision",
        "delta",
        "jackpot_bonus",
        "wager_acceptance",
        "company",
    ];
    type Wager = Wager;
    type Outcome = Roll;
    type Extra = SicboState;
    type Proof = Proof;

    fn hub() -> &'static Hub<DealerTable<Self>> {
        static HUB: std::sync::OnceLock<Hub<DealerTable<SicboRoom>>> = std::sync::OnceLock::new();
        HUB.get_or_init(Hub::default)
    }
    fn new_state(now: i64, bots: usize, opts: &DealerOptions) -> State {
        State::new(now, dealer_bots::roster(bots), opts.beans)
    }
    fn reopen(state: &mut State, now: i64) {
        state.next(now);
    }
    fn restore(state: &mut State, now: i64, planned: bool) {
        if state.result.is_none() && !planned {
            Self::reopen(state, now);
        }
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
    fn valid_stake(wager: &Wager) -> Option<i64> {
        wager.valid().then_some(wager.stake)
    }
    fn commitment(state: &State) -> Option<&str> {
        Some(&state.extra.fairness.commitment.commitment)
    }
    async fn ready_to_settle(
        pool: &PgPool,
        code: &str,
        state: &mut State,
        _now: i64,
        checkpoint: &mut Checkpoint,
    ) -> bool {
        let ready = evidence::ready_to_settle::<Self>(pool, code, state, checkpoint).await;
        if ready {
            // The locked roster carries every bettor's seed: roll at once.
            state.extra.round_seeds = state.settled_player_seeds();
        }
        ready
    }
    fn settle(state: &mut State, now: i64) -> Option<Round> {
        let public_key = crate::draw_fairness::evidence_public_key()?;
        settle_round(state, now, &public_key, sign_evidence)
    }
    fn bonus_credits(round: &Round) -> Vec<(Uuid, i64)> {
        round
            .bettors
            .iter()
            .filter_map(|&(uid, _, _)| {
                round
                    .proof
                    .jackpots
                    .contains(&uid)
                    .then_some((uid, draw_games::sicbo::JACKPOT_BONUS))
            })
            .collect()
    }
    /// Jackpots commit with the round. The play receipts carry the rules
    /// payout only; each bonus is its own idempotent credit.
    async fn credit_bonuses(
        conn: &mut PgConnection,
        _code: &str,
        round: &Round,
    ) -> sqlx::Result<()> {
        for &(uid, _, _) in &round.bettors {
            if round.proof.jackpots.contains(&uid) {
                crate::sicbo::credit_jackpot(
                    &mut *conn,
                    uid,
                    round.round_id,
                    draw_games::sicbo::JACKPOT_BONUS,
                )
                .await?;
            }
        }
        Ok(())
    }
    async fn persist_round_evidence(conn: &mut PgConnection, round: &Round) -> sqlx::Result<()> {
        let proof = sicbo::draw_proof(
            &round.proof.fairness,
            round.result.dice,
            &round.proof.player_seeds,
        );
        evidence::persist_settled::<Self>(conn, round, &round.proof.audit, proof).await
    }
    /// Same receipt as a solo roll, so history renders both alike.
    fn round_receipt(round: &Round) -> Value {
        json!({"dice":round.result.dice,"total":round.result.total,"triple":round.result.triple})
    }
    fn bettor_receipt(round: &Round, uid: Uuid, wager: &Wager, delta: i64) -> Value {
        let proof = &round.proof;
        // The round stores the draw and signed evidence once. Only the
        // bettor's payout and exact acceptance revision belong on their row.
        let mut fields = json!({"side":wager.side,"stake":wager.stake,"won":delta>0,
            "wager_revision":proof.revisions[&uid],
            "fairness":{"side":wager.side,"stake":wager.stake,"won":delta>0,"delta":delta}});
        if round.beans {
            let bonus = if proof.jackpots.contains(&uid) {
                draw_games::sicbo::JACKPOT_BONUS
            } else {
                0
            };
            fields["jackpot_bonus"] = json!(bonus);
            if let Some(seed) = proof.bettor_seeds.get(&uid) {
                draw_games::sicbo::add_jackpot(&mut fields["fairness"], seed, bonus);
            }
        }
        fields
    }
    fn public_fields(code: &str, state: &State, now: i64) -> Value {
        let roster = state.extra.audit.roster.as_ref();
        let fairness_status = if state.result.is_some() {
            "revealed"
        } else {
            "committed"
        };
        json!({"code":code,"round_id":state.round_id,"round_no":state.round_no,
        "unit":state.wallet_unit,
        "phase":if state.result.is_some(){"result"}else{"betting"},"deadline_ms":state.deadline_ms,"server_now_ms":now,
        "bet_close_ms":state.result.is_none().then(|| state.bet_close_ms(BET_LOCK_MS)),
        "fairness_roster":roster,
        "fairness_commitment":&state.extra.fairness.commitment,
        "fairness_status":fairness_status,
        "min_stake":MIN_STAKE,"max_stake":Self::max_stake(state.wallet_unit),"ai":!state.bots.is_empty()})
    }
    fn shown_result(state: &State, roll: &Roll, settled: Option<(&Wager, i64)>) -> Value {
        let reveal = &state.extra.fairness;
        let seeds = &state.extra.round_seeds;
        let mut shown = json!(roll);
        shown["fairness"] = match settled {
            Some((wager, delta)) => settled_proof(
                draw_games::sicbo::payout_proof(reveal, roll.dice, seeds, wager.side, wager.stake),
                delta,
            ),
            None => draw_games::sicbo::draw_proof(reveal, roll.dice, seeds),
        };
        if let Some(audit) = state.extra.audit.proof(None) {
            // The common game view cannot identify the viewer here. The wire
            // sends their receipt separately, and the ledger attaches it by uid.
            shown["fairness"]["audit"] = json!(audit);
        }
        shown
    }
    const TIPS: bool = true;
    fn keep_company(state: &mut State, uid: Uuid, dealer: Dealer) {
        let company = state
            .extra
            .company
            .entry(uid)
            .or_insert(DealerCompany { dealer, hands: 0 });
        company.dealer = dealer;
        company.hands = company.hands.saturating_add(TIP_HANDS);
    }
    fn viewer_extra(state: &State, uid: Uuid, out: &mut Value) {
        out["company"] = json!(state.extra.company.get(&uid));
        evidence::viewer_evidence::<Self>(state, uid, out);
        let bonus = state
            .extra
            .jackpots
            .contains(&uid)
            .then_some(draw_games::sicbo::JACKPOT_BONUS);
        out["jackpot_bonus"] = json!(bonus);
        if state.extra.jackpot_provable && state.deltas.contains_key(&uid) {
            if let Some(seed) = state.player_seeds.get(&uid) {
                draw_games::sicbo::add_jackpot(
                    &mut out["result"]["fairness"],
                    seed,
                    bonus.unwrap_or(0),
                );
            }
        }
    }
}

impl AuditedRoom for SicboRoom {
    type Rules = sicbo::Room;
    fn audit(extra: &SicboState) -> &RoundAudit {
        &extra.audit
    }
    fn audit_mut(extra: &mut SicboState) -> &mut RoundAudit {
        &mut extra.audit
    }
    fn committed(extra: &SicboState) -> &str {
        &extra.fairness.commitment.commitment
    }
    fn signed_wager(wager: &Wager) -> sicbo::Wager {
        sicbo::Wager {
            side: wager.side,
            stake: wager.stake,
        }
    }
}

#[cfg(test)]
pub(crate) fn settle_fixture(state: &mut State, uid: Uuid) -> Round {
    use draw_games::evidence::EvidenceSigner;
    use draw_games::sicbo::{Acceptance, ACCEPTANCE_KIND};

    let signer = EvidenceSigner::new(&[3; 32]);
    let lock = 1_764_633_600_000;
    let wager = state.bets[&uid];
    let seed = state.player_seeds[&uid].clone();
    let server_seed = "c5".repeat(32);
    state.round_id = Uuid::from_u128(0xf47ac10b_58cc_4372_a567_0e02b2c3d479);
    let round_id = state.round_id.to_string();
    let commitment = commit("sicbo-room", &round_id, &server_seed).unwrap();
    let accepted = signer
        .sign(&Acceptance {
            kind: ACCEPTANCE_KIND.into(),
            round_id: round_id.clone(),
            commitment: commitment.commitment.clone(),
            accepted_at_ms: lock - 1,
            revision: 1,
            unit: sicbo::WalletUnit::Beans,
            nonce: "02".repeat(32),
            wager: Some(sicbo::Wager {
                side: wager.side,
                stake: wager.stake,
            }),
            client_seed: Some(seed.clone()),
        })
        .unwrap();
    state.bet_revisions.insert(uid, 1);
    let seeds = vec![seed];
    let roster = signer
        .sign(&sicbo::Roster {
            kind: sicbo::ROSTER_KIND.into(),
            round_id,
            commitment: commitment.commitment.clone(),
            locked_at_ms: lock,
            beacon_round: None,
            active_receipts: vec![sicbo::evidence_hash(&accepted)],
            player_seeds: seeds.clone(),
        })
        .unwrap();
    state.extra.fairness = Reveal {
        commitment,
        server_seed,
        client_seed: String::new(),
    };
    state.extra.round_seeds = seeds;
    state.extra.audit = RoundAudit {
        receipts: BTreeMap::from([(uid, accepted)]),
        roster: Some(roster),
        terminal: None,
    };
    settle_round(state, lock, &signer.public_key(), |claim| {
        signer.sign(claim)
    })
    .unwrap()
}

#[test]
fn game_rule_sicbo_small_big_and_triple_net_payouts() {
    // Cover all 216 ordered rolls. A triple takes precedence on both sides of 10/11.
    for a in 1..=6 {
        for b in 1..=6 {
            for c in 1..=6 {
                let dice = [a, b, c];
                let expected = if a == b && b == c {
                    [-5, -5, 150]
                } else if a + b + c <= 10 {
                    [5, -5, -5]
                } else {
                    [-5, 5, -5]
                };
                let deltas = [Side::Small, Side::Big, Side::Triple]
                    .map(|side| Wager { side, stake: 5 }.delta(dice));
                assert_eq!(deltas, expected, "dice {dice:?}");
            }
        }
    }
}

#[test]
fn sicbo_betting_window_for_first_and_next_round() {
    let mut state = State::new(1_000, vec![], false);
    assert_eq!(state.bet_close_ms(BET_LOCK_MS), 9_000);
    assert_eq!(state.deadline_ms, 10_000);

    state.next(20_000);
    assert_eq!(state.bet_close_ms(BET_LOCK_MS), 28_000);
    assert_eq!(state.deadline_ms, 29_000);
}
