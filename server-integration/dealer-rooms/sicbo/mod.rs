//! 押大小 (Big & Small) dealer rooms ([`room::SicboRoom`] on
//! `crate::game_hub::dealer`): the stakes, payout and draw proof of
//! `draw_games::sicbo`, plus the bean jackpot below. A 金豆 room settles into
//! the shared bean wallet, a 积分 room into its own points; AI co-bettors
//! never touch wallets.
pub mod room;

pub use draw_games::sicbo::{wins, Side, MAX_STAKE, MIN_STAKE};
use uuid::Uuid;

/// Credits a jackpot as its own bonus row ([`crate::bean_ledger::credit`],
/// idempotent on the play's record id) in the settlement transaction, right
/// after the round's play receipts, whose `delta` stays the verifiable rules
/// payout. `false` when the account is erased (nothing to credit).
pub(crate) async fn credit_jackpot(
    conn: &mut crate::db_writer::PgConnection,
    user: Uuid,
    play_record: Uuid,
    bonus: i64,
) -> sqlx::Result<bool> {
    use crate::bean_ledger::{credit, Amount, Leg, Reason, Transfer, TransferError};
    let leg = Leg {
        game: Some("sicbo"),
        ..Leg::new(
            user,
            Reason::SicboJackpot,
            play_record,
            Amount::Credit(bonus),
        )
        .source(play_record)
    };
    match credit(conn, &Transfer::one(leg)).await {
        Ok(_) => Ok(true),
        Err(TransferError::Db(sqlx::Error::RowNotFound)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}
