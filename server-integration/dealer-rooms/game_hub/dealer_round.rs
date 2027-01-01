//! The round every dealer room shares ([`super::dealer::DealerRoom`]):
//! wagers, result, deltas, the road and the room's own points stacks. A game's
//! own fields are flattened into the same checkpoint (`extra`).
use super::{
    dealer_bots::{self, Bot},
    standings::{Finish, RoomStandings},
    throws::RoomThrows,
};
use crate::room_clock::RoomClock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

/// A dealer room's denomination, chosen by the host at creation (金豆/积分)
/// and fixed after.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalletUnit {
    /// The shared gold-bean wallet.
    Beans,
    /// Practice points that exist only inside the room.
    Practice,
}
impl WalletUnit {
    pub fn new(beans: bool) -> Self {
        if beans {
            Self::Beans
        } else {
            Self::Practice
        }
    }
    pub fn beans(self) -> bool {
        self == Self::Beans
    }
    /// The refusal for a wager above what the player can stake.
    pub fn insufficient(self) -> &'static str {
        if self.beans() {
            "insufficient_beans"
        } else {
            "insufficient_chips"
        }
    }
}

/// The stack every player starts with in a points room.
pub const POINTS_STACK: i64 = 1_000;

/// The road: settled rounds, oldest first. Checkpoints serialize the rows as
/// stored; every viewer gets [`Self::raw`], whose rows leave out the round's
/// draw proof. A round's own result frame carries that proof, and its bettors
/// can fetch it afterwards (`<game>-round-proof`); repeated in every row it is
/// hundreds of KB of incompressible hashes and signatures per full frame.
#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct DealerHistory {
    pub(crate) rows: VecDeque<Arc<Value>>,
    #[serde(skip)]
    raw: OnceLock<Box<serde_json::value::RawValue>>,
}

impl Clone for DealerHistory {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows.clone(),
            raw: OnceLock::new(),
        }
    }
}

impl DealerHistory {
    pub(crate) fn raw(&self) -> &serde_json::value::RawValue {
        self.raw
            .get_or_init(|| serde_json::value::to_raw_value(&self.shown()).expect("dealer history"))
    }

    /// The rows as viewers see them.
    pub(crate) fn shown(&self) -> Vec<Value> {
        self.rows.iter().map(|row| Self::shown_row(row)).collect()
    }

    pub(crate) fn shown_row(row: &Value) -> Value {
        match row {
            Value::Object(fields) => fields
                .iter()
                .filter(|(key, _)| *key != "fairness")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            other => other.clone(),
        }
    }
}

/// A `place` request: the bettor's whole wager for one round. `bet: null`
/// cancels it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, bound = "W: Deserialize<'de>")]
pub struct DealerBet<W> {
    pub(crate) round_id: Uuid,
    /// The bettor's wager revision the request was made against.
    pub(crate) bet_revision: u64,
    /// The draw commitment the bettor saw (games with a committed draw).
    #[serde(default)]
    pub(crate) commitment: Option<String>,
    /// 32 random bytes (lowercase hex) from the bettor's browser, folded into
    /// the draw of games with player seeds ([`super::dealer::DealerRoom::PLAYER_SEEDS`]).
    #[serde(default)]
    pub(crate) client_seed: Option<String>,
    pub(crate) bet: Option<W>,
}

/// One settled round, as its boundary checkpoint makes it durable: what every
/// dealer game settles, plus the game's own `proof` (its draw, jackpots …).
pub struct SettledRound<W, O, P> {
    pub(crate) session_id: Uuid,
    pub(crate) round_id: Uuid,
    pub(crate) round_no: i64,
    pub(crate) result: O,
    pub(crate) has_bots: bool,
    /// A gold-bean round settles in the bean ledger, a points round in records.
    pub(crate) beans: bool,
    /// Every human bettor as `(user, wager, delta)`.
    pub(crate) bettors: Vec<(Uuid, W, i64)>,
    pub(crate) proof: P,
}

/// An AI co-bettor's wager this round and when it shows on the table
/// (always before betting closes).
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct BotBet<W> {
    pub(crate) wager: W,
    pub(crate) at_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RoundState<W, O, X> {
    pub(crate) wallet_unit: WalletUnit,
    pub(crate) history_session_id: Uuid,
    pub(crate) throws: RoomThrows,
    pub(crate) round_id: Uuid,
    pub(crate) round_no: i64,
    pub(crate) deadline_ms: i64,
    pub(crate) bets: BTreeMap<Uuid, W>,
    pub(crate) bet_revisions: BTreeMap<Uuid, u64>,
    pub(crate) result: Option<O>,
    pub(crate) deltas: BTreeMap<Uuid, i64>,
    pub(crate) stacks: BTreeMap<Uuid, i64>,
    pub(crate) history: Arc<DealerHistory>,
    pub(crate) bots: Vec<Bot>,
    pub(crate) bot_deltas: BTreeMap<Uuid, i64>,
    #[serde(default = "BTreeMap::new")]
    pub(crate) bot_bets: BTreeMap<Uuid, BotBet<W>>,
    /// The seed each bettor's browser sent with their accepted wager (games
    /// with player seeds). Never shown to other players before settlement.
    /// The draw depends on every accepted seed, so it is fixed only once the
    /// last one arrives; from then on the server holds all of its inputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) player_seeds: BTreeMap<Uuid, String>,
    pub(crate) revision: i64,
    pub(crate) clock: RoomClock,
    pub(crate) standings: RoomStandings,
    #[serde(flatten)]
    pub(crate) extra: X,
}

impl<W, O, X> RoundState<W, O, X> {
    pub(crate) fn settled_player_seeds(&self) -> Vec<String> {
        self.bets
            .keys()
            .filter_map(|user| self.player_seeds.get(user).cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn new_round(
        round_id: Uuid,
        now: i64,
        bet_ms: i64,
        bots: Vec<Bot>,
        beans: bool,
        extra: X,
    ) -> Self {
        Self {
            wallet_unit: WalletUnit::new(beans),
            history_session_id: Uuid::now_v7(),
            throws: Default::default(),
            round_id,
            round_no: 1,
            deadline_ms: now + bet_ms,
            bets: BTreeMap::new(),
            bet_revisions: BTreeMap::new(),
            result: None,
            deltas: BTreeMap::new(),
            stacks: BTreeMap::new(),
            history: Default::default(),
            bots,
            bot_deltas: BTreeMap::new(),
            bot_bets: BTreeMap::new(),
            player_seeds: BTreeMap::new(),
            revision: 0,
            clock: RoomClock::default(),
            standings: Default::default(),
            extra,
        }
    }
    /// Frozen ordered checkpoints share the road. Only a completed round adds a row.
    pub(crate) fn add_history(&mut self, row: Value, limit: usize) {
        let history = Arc::make_mut(&mut self.history);
        history.raw.take();
        history.rows.push_back(Arc::new(row));
        if history.rows.len() > limit {
            history.rows.pop_front();
        }
    }
    pub(crate) fn stack(&self, user: Uuid) -> i64 {
        self.stacks.get(&user).copied().unwrap_or(POINTS_STACK)
    }
    pub(crate) fn bet_close_ms(&self, lock_ms: i64) -> i64 {
        self.deadline_ms - lock_ms
    }
    pub(crate) fn betting_open(&self, now: i64, lock_ms: i64) -> bool {
        self.result.is_none() && now < self.bet_close_ms(lock_ms)
    }
    pub(crate) fn open_bets(&self) -> bool {
        self.result.is_none() && !self.bets.is_empty()
    }
    pub(crate) fn next_round(&mut self, now: i64, bet_ms: i64) {
        self.round_id = Uuid::now_v7();
        self.round_no += 1;
        self.deadline_ms = now + bet_ms;
        self.bets.clear();
        self.bet_revisions.clear();
        self.result = None;
        self.deltas.clear();
        self.bot_deltas.clear();
        self.bot_bets.clear();
        self.player_seeds.clear();
    }
    /// The settled round of `result`, its human `bettors` and the game's `proof`.
    pub(crate) fn settled<P>(
        &self,
        result: O,
        bettors: Vec<(Uuid, W, i64)>,
        proof: P,
    ) -> SettledRound<W, O, P> {
        SettledRound {
            session_id: self.history_session_id,
            round_id: self.round_id,
            round_no: self.round_no,
            result,
            has_bots: !self.bots.is_empty(),
            beans: self.wallet_unit.beans(),
            bettors,
            proof,
        }
    }
    /// Each AI co-bettor that does not sit this round out picks a wager
    /// (`pick`; `None` passes) that shows at a random moment of `[open, close)`.
    pub(crate) fn deal_bot_bets_with(
        &mut self,
        open: i64,
        close: i64,
        mut pick: impl FnMut(&Bot) -> Option<W>,
    ) {
        self.bot_bets.clear();
        for bot in &self.bots {
            if dealer_bots::skips() {
                continue;
            }
            if let Some(wager) = pick(bot) {
                let at_ms = dealer_bots::reveal_at(open, close);
                self.bot_bets.insert(bot.id, BotBet { wager, at_ms });
            }
        }
    }
    /// Settles every wager by `delta`: a bettor's delta (and a points room's
    /// stack), and each bot's cosmetic stack, which never touches a wallet or
    /// the house result. Returns the human bettors as `(user, wager, delta)`.
    pub(crate) fn settle_wagers(
        &mut self,
        delta: impl Fn(&W) -> i64,
        bot_floor: i64,
    ) -> Vec<(Uuid, W, i64)>
    where
        W: Clone,
    {
        let beans = self.wallet_unit.beans();
        let mut bettors = Vec::with_capacity(self.bets.len());
        for (&uid, wager) in &self.bets {
            let delta = delta(wager);
            self.deltas.insert(uid, delta);
            // A bean room's wallets settle through the ledger instead.
            if !beans {
                let stack = self.stack(uid);
                self.stacks.insert(uid, stack + delta);
            }
            bettors.push((uid, wager.clone(), delta));
        }
        for bot in &mut self.bots {
            if let Some(bet) = self.bot_bets.get(&bot.id) {
                let delta = delta(&bet.wager);
                dealer_bots::apply(bot, delta, bot_floor);
                self.bot_deltas.insert(bot.id, delta);
                self.standings
                    .finish(None, &bot.name, Finish::from_delta(delta));
            }
        }
        bettors
    }
    /// When a settled round's result screen ends: the reveal, plus the chip
    /// collection and payout stages only when some wager lost or won.
    pub(crate) fn result_deadline(
        &self,
        now: i64,
        reveal_ms: i64,
        collect_ms: i64,
        payout_ms: i64,
    ) -> i64 {
        let mut collect = false;
        let mut payout = false;
        for delta in self.deltas.values().chain(self.bot_deltas.values()) {
            collect |= *delta < 0;
            payout |= *delta > 0;
        }
        now + reveal_ms + if collect { collect_ms } else { 0 } + if payout { payout_ms } else { 0 }
    }
}

/// A points round's records, in the checkpoint transaction; erased bettors are skipped.
pub(crate) async fn record_practice(
    conn: &mut crate::db_writer::PgConnection,
    game: i16,
    round: Uuid,
    session: Uuid,
    has_bots: bool,
    mut rows: Vec<(Uuid, i64, Value)>,
) -> sqlx::Result<()> {
    let bettors: Vec<_> = rows.iter().map(|row| row.0).collect();
    let locked = crate::db::live_accounts(conn, &bettors).await?;
    rows.retain(|row| locked.binary_search(&row.0).is_ok());
    crate::game_records::record_details(conn, game, round, Some(session), has_bots, true, &rows)
        .await
}

/// Project only applied ledger entries. None means an already committed replay.
pub(crate) async fn settle_plays(
    conn: &mut crate::db_writer::PgConnection,
    plays: &crate::bean_ledger::Posting<'_>,
) -> sqlx::Result<Option<Vec<(Uuid, i64, Value)>>> {
    use crate::bean_ledger::{self, Posted};
    Ok(match bean_ledger::settle(conn, plays).await? {
        Posted::Applied(receipts) => Some(
            plays
                .entries
                .iter()
                .filter(|entry| receipts.iter().any(|r| r.user == entry.user))
                .map(|entry| {
                    (
                        entry.user,
                        entry.delta,
                        bean_ledger::receipt(
                            plays.game,
                            bean_ledger::detail(plays, entry).as_ref(),
                        ),
                    )
                })
                .collect(),
        ),
        Posted::Replayed => None,
    })
}
