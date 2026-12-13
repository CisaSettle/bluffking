use super::{
    select, BotPersona, CompletedSample, Policy, Stats, ARMS, MODES, POLICY, RECIPE_VERSION,
};
use crate::db_writer::PgPool;
use chrono::{DateTime, Datelike, Duration, Utc};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    OnceLock,
};
use tokio::sync::mpsc;
use uuid::Uuid;

const CAPACITY: usize = 256;
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SENDER: OnceLock<mpsc::Sender<Evidence>> = OnceLock::new();

pub(super) fn enabled() -> bool {
    SENDER.get().is_some()
}

/// One stored observation: the exploration seat of one bot hand.
#[derive(Clone, Copy, Debug)]
struct Evidence {
    hand_id: Uuid,
    mode: i16,
    persona: i16,
    arm: i16,
    reward: f64,
    completed_at: DateTime<Utc>,
}

impl CompletedSample {
    fn evidence(&self) -> Option<Evidence> {
        let seat = self.seats.iter().find(|s| s.assignment.exploration)?;
        Some(Evidence {
            hand_id: self.hand_id,
            mode: self.mode,
            persona: i16::from(seat.assignment.persona),
            arm: i16::from(seat.assignment.arm),
            reward: seat.reward,
            completed_at: self.completed_at,
        })
    }
}

/// Call ONLY after the mandatory settlement commits. Optional learning never
/// occupies the business writer and cannot delay actions, settlement or top-ups.
pub fn record(sample: Option<CompletedSample>) {
    // Only the randomized exploration seat is ever evaluated; a hand without
    // one (about 70%) leaves no evidence.
    let Some(evidence) = sample.as_ref().and_then(CompletedSample::evidence) else {
        return;
    };
    if SENDER.get().is_none_or(|s| s.try_send(evidence).is_err()) {
        let dropped = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
        if dropped.is_power_of_two() {
            tracing::warn!(dropped, "poker_ai_learning_sample_dropped");
        }
    }
}

async fn load(pool: &PgPool) -> Result<Policy, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='3s'")
        .execute(&mut *tx)
        .await?;
    let value: Option<serde_json::Value> = sqlx::query_scalar("SELECT policy FROM poker_ai_learning_runs WHERE recipe_version=$1 ORDER BY run_date DESC LIMIT 1")
        .bind(RECIPE_VERSION).fetch_optional(&mut *tx).await?;
    match value {
        None => Ok(Policy::default()),
        Some(v) => serde_json::from_value::<Policy>(v)
            .ok()
            .filter(Policy::valid)
            .ok_or_else(|| sqlx::Error::Protocol("invalid poker learning policy".into())),
    }
}

async fn daily(pool: &PgPool, now: DateTime<Utc>) -> Result<Policy, sqlx::Error> {
    let cutoff = crate::ai_analysis::latest_run_at(now);
    let date = crate::ai_analysis::run_date(cutoff);
    // Train without holding a transaction, DB connection or the active-policy
    // lock. Restarts reload the committed model and skip an already-saved day.
    let base = load(pool).await?;
    if base.run_date.is_some_and(|d| d >= date) {
        return Ok(base);
    }
    let prior = base.river_prior;
    let day = date.num_days_from_ce() as u32;
    let trained = tokio::task::spawn_blocking(move || {
        let _permit = crate::cpu_admission::try_acquire()
            .ok_or_else(|| sqlx::Error::Protocol("river training CPU busy".into()))?;
        Ok::<_, sqlx::Error>(crate::bot::river_model::prior::train_day(prior, day))
    })
    .await
    .map_err(|e| sqlx::Error::Protocol(format!("river training task failed: {e}")))??;
    let (champion, river_audit) = trained.map_or_else(
        || {
            (
                prior,
                serde_json::json!({"status": "retained_incomplete_evaluation"}),
            )
        },
        |(model, audit)| (model, serde_json::json!(audit)),
    );
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='8s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout='1s'")
        .execute(&mut *tx)
        .await?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(2026110905)")
        .fetch_one(&mut *tx)
        .await?;
    if !locked {
        return Err(sqlx::Error::Protocol(
            "poker learning already running".into(),
        ));
    }
    let existing: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT policy FROM poker_ai_learning_runs WHERE recipe_version=$1 AND run_date=$2",
    )
    .bind(RECIPE_VERSION)
    .bind(date)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(value) = existing {
        return serde_json::from_value::<Policy>(value)
            .ok()
            .filter(Policy::valid)
            .ok_or_else(|| sqlx::Error::Protocol("invalid poker learning policy".into()));
    }
    let prior: Option<serde_json::Value> = sqlx::query_scalar("SELECT policy FROM poker_ai_learning_runs WHERE recipe_version=$1 AND run_date<$2 ORDER BY run_date DESC LIMIT 1")
        .bind(RECIPE_VERSION).bind(date).fetch_optional(&mut *tx).await?;
    let mut policy = match prior {
        None => Policy::default(),
        Some(v) => serde_json::from_value::<Policy>(v)
            .ok()
            .filter(Policy::valid)
            .ok_or_else(|| sqlx::Error::Protocol("invalid poker learning prior".into()))?,
    };
    if policy.run_date != base.run_date || policy.river_prior != base.river_prior {
        return Err(sqlx::Error::Protocol("river training prior changed".into()));
    }
    policy.river_prior = champion;
    // One independent randomized focal observation per hand. No hole cards,
    // human identifiers, top-up credits, or correlated non-focal observations.
    // Prior-day holdout is fresh; the preceding 29 days choose the candidate.
    type Row = (i16, i32, i32, bool, i64, f64, f64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT mode,persona::int,arm::int,completed_at >= $2, \
         count(*),avg(reward),coalesce(var_samp(reward),0) \
         FROM poker_ai_learning_hands \
         WHERE recipe_version=$1 AND completed_at >= $3 AND completed_at < $4 \
         GROUP BY 1,2,3,4",
    )
    .bind(RECIPE_VERSION)
    .bind(cutoff - Duration::days(1))
    .bind(cutoff - Duration::days(30))
    .bind(cutoff)
    .fetch_all(&mut *tx)
    .await?;
    let mut stats = [[[[Stats::default(); ARMS]; 2]; 7]; MODES];
    for (mode, persona, arm, holdout, n, mean, variance) in rows {
        if !(0..MODES as i16).contains(&mode)
            || !(0..7).contains(&persona)
            || !(0..ARMS as i32).contains(&arm)
        {
            return Err(sqlx::Error::Protocol(
                "invalid poker learning sample".into(),
            ));
        }
        stats[mode as usize][persona as usize][usize::from(holdout)][arm as usize] =
            Stats { n, mean, variance };
    }
    let mut audit =
        vec![serde_json::json!({"family":"shark_hu_river_selfplay", "evaluation":river_audit})];
    for (mode, personas) in stats.iter().enumerate() {
        for (persona, samples) in personas.iter().enumerate() {
            if persona == BotPersona::Shark as usize {
                continue;
            }
            let old = policy.arms[mode][persona];
            let new = select(old, samples[0], samples[1]);
            policy.arms[mode][persona] = new;
            audit.push(serde_json::json!({"mode":mode,"persona":persona,"old":old,"new":new,
                "status":if old==new {"retained_insufficient_evidence"} else {"promoted"},"train":samples[0],"holdout":samples[1]}));
        }
    }
    policy.run_date = Some(date);
    sqlx::query("INSERT INTO poker_ai_learning_runs(recipe_version,run_date,cutoff,policy,audit) VALUES($1,$2,$3,$4,$5)")
        .bind(RECIPE_VERSION).bind(date).bind(cutoff).bind(serde_json::json!(policy)).bind(serde_json::json!(audit))
        .execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!(%date, recipe_version=RECIPE_VERSION, dropped=DROPPED.load(Ordering::Relaxed), failed=FAILED.load(Ordering::Relaxed), audit=%serde_json::json!(audit), "poker_ai_daily_learning");
    Ok(policy)
}

/// Observations written per statement; the writer drains what is queued.
const WRITE_BATCH: usize = 64;

async fn write_batch(pool: &PgPool, batch: &[Evidence]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT set_config('statement_timeout','2s',true), set_config('lock_timeout','500ms',true)",
    )
    .execute(&mut *tx)
    .await?;
    let column = |f: fn(&Evidence) -> i16| batch.iter().map(f).collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO poker_ai_learning_hands(hand_id,recipe_version,mode,persona,arm,reward,completed_at) \
         SELECT h,$1,m,p,a,r,t FROM unnest($2::uuid[],$3::int2[],$4::int2[],$5::int2[],$6::float8[],$7::timestamptz[]) x(h,m,p,a,r,t) \
         ON CONFLICT(hand_id) DO NOTHING",
    )
    .bind(RECIPE_VERSION)
    .bind(batch.iter().map(|e| e.hand_id).collect::<Vec<_>>())
    .bind(column(|e| e.mode))
    .bind(column(|e| e.persona))
    .bind(column(|e| e.arm))
    .bind(batch.iter().map(|e| e.reward).collect::<Vec<_>>())
    .bind(batch.iter().map(|e| e.completed_at).collect::<Vec<_>>())
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Optional evidence expires after 35 days; evaluation audits remain durable.
/// Rows removed per short delete transaction; a run repeats until a batch
/// comes back short, never one unbounded cleanup transaction.
const PRUNE_BATCH: u64 = 1000;
const PRUNE_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

async fn prune_batch(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='2s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *tx)
        .await?;
    let removed = sqlx::query("DELETE FROM poker_ai_learning_hands WHERE hand_id IN (SELECT hand_id FROM poker_ai_learning_hands WHERE completed_at < now() - interval '35 days' ORDER BY completed_at LIMIT 1000)")
        .execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(removed)
}

/// Once a day at 06:00 Asia/Singapore (owner 2026-11-11): bounded batches with
/// a short pause between them until the expired backlog is gone.
async fn prune(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut removed = 0;
    while !crate::release_handoff::draining() {
        let batch = prune_batch(pool).await?;
        removed += batch;
        if batch < PRUNE_BATCH {
            break;
        }
        tokio::time::sleep(PRUNE_PAUSE).await;
    }
    Ok(removed)
}

/// Only the authoritative runtime starts this worker. Worktrees never train
/// the shared canonical DB. Startup reload + idempotent catch-up, then 05:00 SGT;
/// expired evidence is pruned daily at 06:00 SGT.
pub async fn run(pool: PgPool) {
    let pool = crate::bot_adapt_store::background_pool(&pool);
    // A failed read must not start experiments with a silently reset champion.
    loop {
        match load(&pool).await {
            Ok(policy) => {
                *POLICY.write().unwrap_or_else(|e| e.into_inner()) = policy;
                break;
            }
            Err(error) => {
                tracing::warn!(%error,"poker_ai_learning_load_failed");
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        }
    }
    let (sender, mut receiver) = mpsc::channel(CAPACITY);
    if SENDER.set(sender).is_err() {
        return;
    }
    let retention_pool = pool.clone();
    tokio::spawn(async move {
        loop {
            crate::nightly::sleep_until_sgt(6, 0).await;
            if crate::release_handoff::draining() {
                return;
            }
            match prune(&retention_pool).await {
                Ok(0) => {}
                Ok(rows) => tracing::info!(rows, "poker_ai_learning_retention_pruned"),
                Err(error) => tracing::warn!(%error,"poker_ai_learning_retention_failed"),
            }
        }
    });
    let writer_pool = pool.clone();
    tokio::spawn(async move {
        let mut batch = Vec::with_capacity(WRITE_BATCH);
        while receiver.recv_many(&mut batch, WRITE_BATCH).await > 0 {
            if let Err(error) = write_batch(&writer_pool, &batch).await {
                let before = FAILED.fetch_add(batch.len() as u64, Ordering::Relaxed);
                let failed = before + batch.len() as u64;
                if before == 0 || failed.ilog2() > before.ilog2() {
                    tracing::warn!(%error, failed,"poker_ai_learning_sample_failed");
                }
            }
            batch.clear();
        }
    });
    loop {
        if crate::release_handoff::draining() {
            return;
        }
        let delay = match daily(&pool, Utc::now()).await {
            Ok(policy) => {
                *POLICY.write().unwrap_or_else(|e| e.into_inner()) = policy;
                let now = Utc::now();
                (crate::ai_analysis::next_run_at(now) - now)
                    .to_std()
                    .unwrap_or_default()
            }
            Err(error) => {
                tracing::warn!(%error,"poker_ai_daily_learning_failed");
                std::time::Duration::from_secs(300)
            }
        };
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This runs the real daily job and leaves its due row in the canonical
    /// local database. It never creates, overwrites or cleans up test records.
    #[tokio::test]
    #[ignore = "records the current due learning run in the owner's local bluffking database"]
    async fn local_daily_shark_policy_survives_reconnect_and_duplicate_run() {
        let url = std::env::var("DATABASE_URL").expect("use the local env profile");
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        assert!(matches!(
            options.get_host(),
            "localhost" | "127.0.0.1" | "::1"
        ));
        assert_eq!(options.get_database(), Some("bluffking"));
        let connect = || async {
            PgPool::from(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .connect_with(options.clone())
                    .await
                    .unwrap(),
            )
            .into_observability()
        };
        let now = Utc::now();
        let date = crate::ai_analysis::run_date(crate::ai_analysis::latest_run_at(now));
        let saved = |pool: PgPool| async move {
            sqlx::query_as::<_, (DateTime<Utc>, serde_json::Value, serde_json::Value)>(
                "SELECT computed_at,policy,audit FROM poker_ai_learning_runs WHERE recipe_version=$1 AND run_date=$2",
            ).bind(RECIPE_VERSION).bind(date).fetch_all(&pool).await.unwrap()
        };
        let writer = connect().await;
        let existed = !saved(writer.clone()).await.is_empty();
        let first = daily(&writer, now).await.unwrap();
        let rows = saved(writer.clone()).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, serde_json::json!(&first));
        assert_eq!(first.run_date, Some(date));
        writer.close().await;
        drop(writer);

        let fresh = connect().await;
        let loaded = load(&fresh).await.unwrap();
        let repeated = daily(&fresh, now).await.unwrap();
        assert_eq!(rows[0].1, serde_json::json!(loaded));
        assert_eq!(rows[0].1, serde_json::json!(repeated));
        assert_eq!(rows, saved(fresh.clone()).await);
        let evaluation = rows[0]
            .2
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["family"] == "shark_hu_river_selfplay")
            .unwrap();
        assert_eq!(evaluation["evaluation"]["holdout_roots"], 8);
        eprintln!("local DB v{RECIPE_VERSION} date={date} existing={existed} rows={} stable_after_reconnect_and_repeat=true {}", rows.len(), evaluation["evaluation"]);
        fresh.close().await;
    }
}
