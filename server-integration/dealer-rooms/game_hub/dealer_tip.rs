//! Tips to a dealer room's croupier: a fixed price in account gold beans, also
//! at a points table. A tip buys presentation only ([`DealerCompany`]); the
//! draw, the odds and every wager are untouched by it.
use crate::bean_ledger::{self, Amount, Leg, Reason, Transfer, TransferError};
use crate::db_writer::PgPool;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Gold beans one tip costs.
pub const TIP_BEANS: i64 = 100;
/// Hands of company one tip buys.
pub const TIP_HANDS: u16 = 3;

/// The croupiers a player can tip (`useTableDealer` ids).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dealer {
    Classic,
    Qipao,
    Suit,
    Vivi,
    Sweet,
    Noir,
}

/// The croupier keeping a tipper company, and for how many more of the hands
/// they bet on. Zero during the result of the last one.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct DealerCompany {
    pub(crate) dealer: Dealer,
    pub(crate) hands: u16,
}

/// A finished tip on its way back to the room actor.
pub struct DealerTip {
    pub(crate) user: Uuid,
    pub(crate) conn: u64,
    /// The socket request to answer.
    pub(crate) id: u64,
    pub(crate) dealer: Dealer,
    /// `Ok(false)`: this request was already paid and served.
    pub(crate) paid: Result<bool, &'static str>,
}

/// Charges one tip, once per `request`. `Ok(false)` is a replay.
pub async fn pay(pool: &PgPool, user: Uuid, request: Uuid) -> Result<bool, &'static str> {
    // Finish and project a committed spend even while a release drains.
    let Some(_handoff) = crate::release_handoff::admit_request(false) else {
        return Err("storage_unavailable");
    };
    match charge(pool, user, request).await {
        Ok(applied) => {
            // The table's next frame shows the balance after the tip.
            let read = || crate::beans_read_memory::ensure(pool, user);
            let _ = crate::beans_read_memory::read_after_publication(pool, read).await;
            Ok(applied)
        }
        Err(TransferError::Insufficient { .. }) => Err("insufficient_beans"),
        Err(error) => {
            let error = sqlx::Error::from(error);
            tracing::warn!(%user, %error, "dealer_tip_failed");
            Err("storage_unavailable")
        }
    }
}

async fn charge(pool: &PgPool, user: Uuid, request: Uuid) -> Result<bool, TransferError> {
    // Held until the spend is committed and published.
    let _mutation = crate::beans_read_memory::mutation(pool, Some(user));
    let mut tx = pool.begin().await?;
    crate::db::require_active_users(&mut tx, &[user]).await?;
    let leg = Leg::new(user, Reason::DealerTip, request, Amount::Spend(TIP_BEANS)).source(request);
    let applied = bean_ledger::transfer(pool, &mut tx, &Transfer::one(leg))
        .await?
        .applied();
    let committed = tx.commit().await;
    crate::beans_read_memory::invalidate_user(pool, user);
    committed?;
    if applied {
        bean_ledger::project_external_credit(user, -TIP_BEANS);
    }
    Ok(applied)
}
