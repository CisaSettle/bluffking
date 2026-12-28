//! Deterministic production rules and a network-free, independently runnable verifier.
pub const MAX_ALL_IN_BEANS: i64 = 100_000_000;

pub mod baccarat;
pub mod beacon;
pub mod bean_tools;
pub mod board;
pub mod claw;
pub mod document;
pub mod evidence;
pub mod fruit;
pub mod lottery;
pub mod marbles;
mod merkle_cards;
pub mod proof;
pub mod puzzle2048;
pub mod room_evidence;
pub mod roulette;
pub mod scratch;
pub mod sicbo;
pub mod slots;
pub mod solo;
pub mod tournament_deal;
pub mod yuxiaxie;

pub fn verify(proof: &serde_json::Value) -> Result<serde_json::Value, String> {
    match proof.get("kind").and_then(serde_json::Value::as_str) {
        Some(baccarat::GAME) => baccarat::verify(proof),
        Some(baccarat::SHUFFLE_GAME) => baccarat::verify_shuffle(proof),
        Some(tournament_deal::GAME) => tournament_deal::verify(proof),
        Some("board-replay") => board::verify(proof),
        Some("lottery") => lottery::verify(proof),
        Some("scratch") => scratch::verify(proof),
        Some(
            "sicbo" | "sicbo-room" | sicbo::VOID_KIND | sicbo::ACCEPTANCE_KIND | sicbo::ROSTER_KIND,
        ) => sicbo::verify(proof),
        Some(
            "yuxiaxie-room"
            | yuxiaxie::BEACON_GAME
            | yuxiaxie::ROOM_GAME
            | yuxiaxie::VOID_KIND
            | yuxiaxie::ACCEPTANCE_KIND
            | yuxiaxie::ROSTER_KIND,
        ) => yuxiaxie::verify(proof),
        Some(
            roulette::ROOM_GAME
            | roulette::VOID_KIND
            | roulette::ACCEPTANCE_KIND
            | roulette::ROSTER_KIND,
        ) => roulette::verify_room(proof),
        Some(kind) if solo::supports(kind) => solo::verify(proof),
        _ => Err("Unknown proof kind".into()),
    }
}
