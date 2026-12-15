//! The client-facing challenge of an immediate draw (scratch card): its offer
//! id, server-seed commitment and the client seed. Offers live in
//! `draw_commitments` and are written and consumed by the lottery runtime.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub offer_id: Uuid,
    pub commitment: String,
    pub client_seed: String,
}

use draw_games::evidence::{EvidenceSigner, SignedEvidence};
use std::sync::OnceLock;

static SIGNER: OnceLock<EvidenceSigner> = OnceLock::new();

pub async fn initialize_signer(pool: &crate::db_writer::PgPool) -> sqlx::Result<()> {
    let seed: Vec<u8> =
        sqlx::query_scalar("SELECT seed FROM public.draw_evidence_signing_key WHERE singleton")
            .fetch_one(pool)
            .await?;
    let seed: [u8; 32] = seed
        .try_into()
        .map_err(|_| sqlx::Error::Protocol("invalid draw evidence signing key".into()))?;
    SIGNER.get_or_init(|| EvidenceSigner::new(&seed));
    Ok(())
}

pub fn evidence_public_key() -> Option<String> {
    SIGNER.get().map(EvidenceSigner::public_key)
}

pub async fn public_key() -> Response {
    match evidence_public_key() {
        Some(key) => Json(json!({"algorithm": "Ed25519", "public_key": key})).into_response(),
        None => crate::handlers::respond::error_code(
            StatusCode::SERVICE_UNAVAILABLE,
            "draw_evidence_key_unavailable",
        ),
    }
}

pub fn sign_evidence<T: Serialize>(claim: &T) -> Result<SignedEvidence, String> {
    SIGNER
        .get()
        .ok_or("draw evidence signer is unavailable")?
        .sign(claim)
}
