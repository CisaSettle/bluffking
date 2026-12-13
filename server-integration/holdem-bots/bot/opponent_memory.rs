//! Cross-table Shark memory of human opponents: each player's public-action
//! reads, keyed by user and game family, so a Shark meeting someone again
//! starts from what it saw before instead of a blank seat.
//!
//! Optional bot state, never a ledger. Table code touches only an in-process
//! cache under a short std mutex and never awaits SQL: loads run as bounded
//! background tasks on a dedicated side pool (two read connections plus the
//! facade's one write connection), writes go behind
//! through a bounded channel coalesced per user and family, and every failure,
//! timeout or full queue only drops and logs. Profiles never reach clients.
//!
//! Hold'em tables add each settled hand's observations to the shared cache.
//! An account seated at multiple tables gets one combined rolling history.
//! Before the first load, a seat keeps local observations to merge when ready.
use super::OpponentStats;
use crate::db_writer::PgPool;
use crate::shortdeck::bot::SeatRead;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    LazyLock, Mutex, OnceLock,
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use uuid::Uuid;

mod holdem;
pub use holdem::{bind, observe};

/// Games whose reads mean different things never share a profile, and no-stakes
/// play never feeds real-value tables: a style faked for free at practice or
/// points tables must not steer a Shark where gold beans are at stake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// Session hold'em without gold beans: solo/AI practice, points rooms.
    HoldemPractice = 0,
    /// Short deck without gold beans (standing-style VPIP, shown aggression).
    ShortDeckPractice = 2,
    /// Session hold'em settling in gold beans (public or private).
    HoldemBeans = 3,
    /// Short deck settling in gold beans.
    ShortDeckBeans = 4,
}

impl Family {
    pub fn holdem(beans: bool) -> Self {
        if beans {
            Self::HoldemBeans
        } else {
            Self::HoldemPractice
        }
    }
    pub fn short_deck(beans: bool) -> Self {
        if beans {
            Self::ShortDeckBeans
        } else {
            Self::ShortDeckPractice
        }
    }
    fn is_short_deck(self) -> bool {
        matches!(self, Self::ShortDeckPractice | Self::ShortDeckBeans)
    }
}

#[derive(Clone)]
enum Profile {
    Reads(Box<OpponentStats>),
    ShortDeck(SeatRead),
}

enum Slot {
    Loading(Instant),
    Failed(Instant),
    Ready(Profile, Instant),
}

const CACHE_CAP: usize = 4096;
const IDLE: Duration = Duration::from_secs(30 * 60);
const RETRY: Duration = Duration::from_secs(60);
const LOAD_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LOADS: usize = 16;
const QUEUE: usize = 1024;
const BATCH: usize = 64;
const FLUSH_EVERY: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);

static POOL: OnceLock<PgPool> = OnceLock::new();
static WRITER: OnceLock<mpsc::Sender<(Uuid, Family, Profile)>> = OnceLock::new();
static CACHE: LazyLock<Mutex<HashMap<(Uuid, Family), Slot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LOADS: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

fn cache() -> std::sync::MutexGuard<'static, HashMap<(Uuid, Family), Slot>> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rare_warn(counter: &AtomicU64, what: &'static str, error: &dyn std::fmt::Display) {
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(%error, count = n, what, "poker_opponent_memory_degraded");
    }
}

/// Start the side pool and the write-behind worker. Without it every call is
/// a cheap no-op and Sharks keep only table-local reads.
pub fn init(pool: &PgPool) {
    let side = crate::bot_adapt_store::background_pool(pool);
    if POOL.set(side.clone()).is_err() {
        return;
    }
    let (sender, receiver) = mpsc::channel(QUEUE);
    if WRITER.set(sender).is_ok() {
        tokio::spawn(write_loop(side, receiver));
    }
}

/// Start a background load unless one is running, recently failed, or the
/// load budget is spent (then a later hand asks again).
fn ensure(cache: &mut HashMap<(Uuid, Family), Slot>, user: Uuid, family: Family, now: Instant) {
    let start = match cache.get(&(user, family)) {
        Some(Slot::Ready(..)) => false,
        Some(Slot::Loading(at)) => now.duration_since(*at) > LOAD_TIMEOUT * 4,
        Some(Slot::Failed(at)) => now.duration_since(*at) > RETRY,
        None => true,
    };
    if !start {
        return;
    }
    let (Some(pool), Ok(runtime)) = (POOL.get(), tokio::runtime::Handle::try_current()) else {
        return;
    };
    if LOADS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_LOADS).then_some(n + 1)
        })
        .is_err()
    {
        return;
    }
    if cache.len() >= CACHE_CAP {
        evict(cache, now);
    }
    cache.insert((user, family), Slot::Loading(now));
    let pool = pool.clone();
    runtime.spawn(async move {
        struct Release;
        impl Drop for Release {
            fn drop(&mut self) {
                LOADS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _release = Release;
        let slot = match tokio::time::timeout(LOAD_TIMEOUT, load(&pool, user, family)).await {
            Ok(Ok(profile)) => Slot::Ready(profile, Instant::now()),
            Ok(Err(error)) => {
                rare_warn(&FAILED, "load", &error);
                Slot::Failed(Instant::now())
            }
            Err(error) => {
                rare_warn(&FAILED, "load", &error);
                Slot::Failed(Instant::now())
            }
        };
        let mut cache = self::cache();
        // A slot that became Ready meanwhile is newer than this read.
        if !matches!(cache.get(&(user, family)), Some(Slot::Ready(..))) {
            cache.insert((user, family), slot);
        }
    });
}

fn evict(cache: &mut HashMap<(Uuid, Family), Slot>, now: Instant) {
    cache.retain(|_, slot| match slot {
        Slot::Ready(_, touched) => now.duration_since(*touched) < IDLE,
        Slot::Loading(at) => now.duration_since(*at) < LOAD_TIMEOUT * 4,
        Slot::Failed(at) => now.duration_since(*at) < RETRY,
    });
    if cache.len() >= CACHE_CAP {
        // Still full of active players: shed the stalest quarter. They
        // reload from the database the next time they meet a Shark.
        let mut ready: Vec<_> = cache
            .iter()
            .filter_map(|(key, slot)| match slot {
                Slot::Ready(_, touched) => Some((*touched, *key)),
                _ => None,
            })
            .collect();
        ready.sort_unstable_by_key(|(touched, _)| *touched);
        for (_, key) in ready.into_iter().take(CACHE_CAP / 4) {
            cache.remove(&key);
        }
    }
}

fn enqueue(user: Uuid, family: Family, profile: Profile) {
    if WRITER
        .get()
        .is_none_or(|w| w.try_send((user, family, profile)).is_err())
    {
        rare_warn(&DROPPED, "write_queue_full", &"dropped");
    }
}

/// The player's short-deck history for this stakes context (including this
/// table once loaded), or `None` while it loads or is unavailable.
pub fn short_deck_read(user: Uuid, beans: bool) -> Option<SeatRead> {
    let family = Family::short_deck(beans);
    let now = Instant::now();
    let mut cache = cache();
    ensure(&mut cache, user, family, now);
    match cache.get_mut(&(user, family)) {
        Some(Slot::Ready(Profile::ShortDeck(read), touched)) => {
            *touched = now;
            Some(*read)
        }
        _ => None,
    }
}

/// Add one settled short-deck hand to a loaded history. Before the history
/// loads the hand only counts in the table standings.
pub fn observe_short_deck(user: Uuid, beans: bool, hand: SeatRead) {
    if POOL.get().is_none() {
        return;
    }
    let family = Family::short_deck(beans);
    let now = Instant::now();
    let updated = {
        let mut cache = cache();
        ensure(&mut cache, user, family, now);
        match cache.get_mut(&(user, family)) {
            Some(Slot::Ready(Profile::ShortDeck(read), touched)) => {
                *touched = now;
                let add = |a: u32, b: u32| a.saturating_add(b);
                *read = SeatRead {
                    vpip_hands: add(read.vpip_hands, hand.vpip_hands),
                    vpip_samples: add(read.vpip_samples, hand.vpip_samples),
                    agg_showdowns: add(read.agg_showdowns, hand.agg_showdowns),
                    agg_showdowns_weak: add(read.agg_showdowns_weak, hand.agg_showdowns_weak),
                };
                // Same recency bound as hold'em: ratios kept, old play fades.
                if read.vpip_samples > 400 {
                    read.vpip_hands =
                        (u64::from(read.vpip_hands) * 400 / u64::from(read.vpip_samples)) as u32;
                    read.vpip_samples = 400;
                }
                if read.agg_showdowns > 100 {
                    read.agg_showdowns_weak = (u64::from(read.agg_showdowns_weak) * 100
                        / u64::from(read.agg_showdowns))
                        as u32;
                    read.agg_showdowns = 100;
                }
                Some(*read)
            }
            _ => None,
        }
    };
    if let Some(read) = updated {
        enqueue(user, family, Profile::ShortDeck(read));
    }
}

async fn load(pool: &PgPool, user: Uuid, family: Family) -> Result<Profile, sqlx::Error> {
    let mut tx = pool.begin_read().await?;
    sqlx::query("SET LOCAL statement_timeout='1500ms'")
        .execute(&mut *tx)
        .await?;
    let value: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT stats FROM poker_opponent_profiles WHERE user_id=$1 AND family=$2",
    )
    .bind(user)
    .bind(family as i16)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    // A missing or unreadable profile starts with no observations.
    Ok(if family.is_short_deck() {
        Profile::ShortDeck(
            value
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default(),
        )
    } else {
        let mut stats: OpponentStats = value
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        stats.profile_owner = None;
        Profile::Reads(Box::new(stats))
    })
}

async fn flush(pool: &PgPool, batch: &[((Uuid, Family), Profile)]) -> Result<(), sqlx::Error> {
    let mut users = Vec::with_capacity(batch.len());
    let mut families = Vec::with_capacity(batch.len());
    let mut stats = Vec::with_capacity(batch.len());
    for ((user, family), profile) in batch {
        let value = match profile {
            Profile::Reads(reads) => serde_json::to_value(**reads),
            Profile::ShortDeck(read) => serde_json::to_value(read),
        };
        let Ok(value) = value else { continue };
        users.push(*user);
        families.push(*family as i16);
        stats.push(value);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *tx)
        .await?;
    // Accounts deleted meanwhile are skipped rather than failing the batch.
    sqlx::query(
        "INSERT INTO poker_opponent_profiles(user_id,family,stats,updated_at) \
         SELECT p.user_id,p.family,p.stats,now() \
           FROM UNNEST($1::uuid[],$2::smallint[],$3::jsonb[]) AS p(user_id,family,stats) \
          WHERE EXISTS(SELECT 1 FROM users u WHERE u.id=p.user_id) \
         ON CONFLICT(user_id,family) DO UPDATE SET stats=EXCLUDED.stats,updated_at=EXCLUDED.updated_at",
    )
    .bind(&users)
    .bind(&families)
    .bind(&stats)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Profiles idle for 180 days expire, at most 1000 rows per hour.
async fn prune(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM poker_opponent_profiles WHERE (user_id,family) IN \
         (SELECT user_id,family FROM poker_opponent_profiles \
           WHERE updated_at < now() - interval '180 days' ORDER BY updated_at LIMIT 1000)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

async fn write_loop(pool: PgPool, mut receiver: mpsc::Receiver<(Uuid, Family, Profile)>) {
    let mut pending: HashMap<(Uuid, Family), Profile> = HashMap::new();
    let mut tick = tokio::time::interval(FLUSH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut next_prune = Instant::now() + Duration::from_secs(300);
    let mut next_evict = Instant::now() + Duration::from_secs(60);
    loop {
        tokio::select! {
            item = receiver.recv() => {
                let Some((user, family, profile)) = item else { return };
                // Coalesce: only the newest reads per player and family.
                if pending.len() < QUEUE * 4 || pending.contains_key(&(user, family)) {
                    pending.insert((user, family), profile);
                } else {
                    rare_warn(&DROPPED, "write_pending_full", &"dropped");
                }
            }
            _ = tick.tick() => {
                if !pending.is_empty() {
                    let batch: Vec<_> = pending.drain().collect();
                    for (index, chunk) in batch.chunks(BATCH).enumerate() {
                        let written = tokio::time::timeout(WRITE_TIMEOUT, flush(&pool, chunk)).await;
                        let error = match written {
                            Ok(Ok(())) => continue,
                            Ok(Err(error)) => error.to_string(),
                            Err(error) => error.to_string(),
                        };
                        rare_warn(&FAILED, "write", &error);
                        // Keep the unwritten reads for the next tick (newer
                        // ones that arrived meanwhile win) and stop for now.
                        for (key, profile) in &batch[index * BATCH..] {
                            if pending.len() < QUEUE * 4 {
                                pending.entry(*key).or_insert_with(|| profile.clone());
                            }
                        }
                        break;
                    }
                }
                let now = Instant::now();
                // Idle players leave the cache once a minute, so a later table
                // reloads the database row rather than trusting old memory.
                if now >= next_evict {
                    next_evict = now + Duration::from_secs(60);
                    evict(&mut cache(), now);
                }
                // Shared-DB maintenance belongs to the owning runtime only.
                if now >= next_prune && !crate::local_runtime::worktree_backend() {
                    next_prune = now + Duration::from_secs(3600);
                    match tokio::time::timeout(WRITE_TIMEOUT, prune(&pool)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => rare_warn(&FAILED, "prune", &error),
                        Err(error) => rare_warn(&FAILED, "prune", &error),
                    }
                }
            }
        }
    }
}
