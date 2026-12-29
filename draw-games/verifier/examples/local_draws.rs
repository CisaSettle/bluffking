//! Synthetic, deterministic demonstrations. All seeds and the signing key
//! are public examples. Never use these constants in a real game.
use draw_games::{
    baccarat::{shuffle, ShoeTree},
    evidence::EvidenceSigner,
    lottery::{DrawProof, Game, Plan},
    marbles,
    proof::{commit, dealer_client_seed, Reveal},
    room_evidence::{evidence_hash, Acceptance, Audit, Roster, Terminal, WalletUnit},
    yuxiaxie::{self as fish, Room, Symbol},
};
use serde_json::{json, Value};

fn fish_proof(secret: &[u8; 32], player: String) -> Result<Value, String> {
    let signer = EvidenceSigner::new(&[3; 32]);
    let id = "00000000-0000-4000-8000-000000000001".to_owned();
    let server_seed = hex::encode(secret);
    let commitment = commit(fish::ROOM_GAME, &id, &server_seed)?;
    let bets = fish::Bets::from([(Symbol::Gourd, 10)]);
    let acceptance = signer.sign(&Acceptance {
        kind: fish::ACCEPTANCE_KIND.into(),
        round_id: id.clone(),
        commitment: commitment.commitment.clone(),
        accepted_at_ms: 1_700_000_000_000,
        revision: 1,
        unit: WalletUnit::Practice,
        nonce: hex::encode([4; 32]),
        wager: Some(bets.clone()),
        client_seed: Some(player.clone()),
    })?;
    let players = vec![player];
    let roster = signer.sign(&Roster {
        kind: fish::ROSTER_KIND.into(),
        round_id: id.clone(),
        commitment: commitment.commitment.clone(),
        locked_at_ms: 1_700_000_007_000,
        beacon_round: None,
        active_receipts: vec![evidence_hash::<Room>(&acceptance)],
        player_seeds: players.clone(),
    })?;
    let reveal = Reveal {
        commitment,
        server_seed,
        client_seed: dealer_client_seed(fish::ROOM_GAME, &players)?,
    };
    let (dice, locked) = fish::draw_audited(&reveal, &roster, &signer.public_key(), &players)?;
    let terminal = signer.sign(&Terminal {
        kind: fish::SETTLEMENT_KIND.into(),
        round_id: id,
        commitment: reveal.commitment.commitment.clone(),
        recorded_at_ms: locked + 1,
        reason: None,
        roster_hash: Some(evidence_hash::<Room>(&roster)),
        outcome: Some(dice),
    })?;
    let mut result = fish::with_payout(fish::draw_proof(&reveal, &players, dice), dice, &bets);
    result["audit"] = json!(Audit {
        roster,
        terminal,
        acceptance: Some(acceptance),
        beacon: None
    });
    Ok(result)
}

fn main() -> Result<(), String> {
    let game = std::env::args()
        .nth(1)
        .ok_or("Specify yuxiaxie, baccarat, marbles or a number lottery")?;
    let secret = [1; 32];
    let player = hex::encode([2; 32]);
    let period = 1_700_000_003_000;
    let proof = match game.as_str() {
        "yuxiaxie" => fish_proof(&secret, player)?,
        "baccarat" => {
            let plan = shuffle::Plan::new(
                "00000000-0000-4000-8000-000000000002".into(),
                period,
                &secret,
            );
            let players = vec![player];
            let (cards, salts) = shuffle::derive(&plan, &players, &secret)?;
            let root = ShoeTree::new(&plan.draw_id, &cards, &salts).root();
            json!(shuffle::Proof::new(
                plan,
                players,
                &secret,
                root,
                cards.len()
            ))
        }
        "marbles" => {
            let id = "00000000-0000-4000-8000-000000000003";
            let server_seed = hex::encode(secret);
            let reveal = Reveal {
                commitment: commit("marbles", id, &server_seed)?,
                server_seed,
                client_seed: player,
            };
            let play = marbles::Play {
                bet: 50,
                marbles: 5,
                level: marbles::Level::Classic,
            };
            let result = marbles::settle(&play, &mut reveal.entropy()?)?;
            json!({"kind": "marbles", "request_id": id, "reveal": reveal, "result": result})
        }
        name => {
            let plan = Plan::new(Game::parse(name).ok_or("Unknown game")?, period, &secret)?;
            json!(DrawProof::new(plan, hex::encode(secret), vec![player])?)
        }
    };
    draw_games::document::verify_document(&proof, None)?;
    println!("{proof}");
    Ok(())
}
