use serde_json::{json, Value};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub fn verify_draw(document: &str, receipt: Option<String>) -> String {
    let result = verify(document, receipt.as_deref());
    match result {
        Ok(verified) => verified.to_string(),
        Err(reason) => json!({"outcome": "rejected", "reason": reason}).to_string(),
    }
}

fn verify(document: &str, receipt: Option<&str>) -> Result<Value, String> {
    if document.len() + receipt.map_or(0, str::len) > 1_048_576 {
        return Err("Proof and receipt exceed 1 MiB".into());
    }
    let document: Value = serde_json::from_str(document).map_err(|error| error.to_string())?;
    let receipt = receipt
        .map(serde_json::from_str::<Value>)
        .transpose()
        .map_err(|error| error.to_string())?;
    if receipt.as_ref().is_some_and(|value| !value.is_object()) {
        return Err("Receipt must be a JSON object".into());
    }
    draw_games::document::verify_document(&document, receipt.as_ref())
}

/// 同屏双人象棋: replays `moves` (`[[from, to], …]`) through the same
/// [`Game`] the server's xiangqi rooms run, and returns the position the
/// client draws — FEN, side to move, check, the move list, the legal moves
/// and the outcome (mate, 困毙, 长将, repetition, move limit, bare material).
/// Replay stops at the first move that is not legal; `accepted` says how many
/// were played, so a stale or tampered saved game shrinks to its legal prefix.
#[wasm_bindgen]
pub fn xiangqi_replay(moves: &str) -> String {
    use draw_games::board::xiangqi::{Game, Move};
    let moves: Vec<[u8; 2]> = if moves.len() > 65_536 {
        Vec::new()
    } else {
        serde_json::from_str(moves).unwrap_or_default()
    };
    let mut game = Game::new();
    let mut accepted = 0;
    for [from, to] in moves {
        if !game.play(Move::new(from, to)) {
            break;
        }
        accepted += 1;
    }
    let legal: Vec<[u8; 2]> = game
        .legal_moves()
        .into_iter()
        .map(|m| [m.from, m.to])
        .collect();
    json!({
        "accepted": accepted,
        "fen": game.board.fen(),
        "turn": game.turn(),
        "in_check": game.board.in_check(game.turn()),
        "moves": game.moves,
        "last": game.moves.last().map(|m| [m.from, m.to]),
        "legal": legal,
        "outcome": game.outcome,
    })
    .to_string()
}
