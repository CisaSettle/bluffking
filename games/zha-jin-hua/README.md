# Zha Jin Hua (炸金花): free in the browser, source in this repository

[中文](../炸金花/) · [All games](../) · [Repository home](../../)

BluffKing Zha Jin Hua (Chinese three-card poker, also called Golden Flower) runs in a phone or desktop browser with no download. This page lists all of the game's source in this repository: rules, the hand state machine, dealing proofs and the table bots.

## Play

- [Practise against AI as a guest](https://app.bluffking.ai/games/zjh?mode=bot&currency=practice&lang=en): blind bets, looking at your cards and comparisons.
- [View public Zha Jin Hua tables](https://app.bluffking.ai/lobby?game=zjh&lang=en). Sign in with a free account to take a seat. Check the lobby to see who is playing. Bots may fill empty seats.
- [Rules and friend rooms](https://bluffking.ai/en/product/zjh/). Sign in to host a 2–10 player friend room.

Hand order: three of a kind > straight flush > flush > straight > pair > high card.

Every table uses virtual chips. Practice chips and gold beans have no cash value and cannot be bought, topped up or cashed out.

## Where the source is

| Looking for | Location |
|---|---|
| Hand ranks and comparison rules | [`zjh/rules.rs`](../../server-integration/zjh/rules.rs) |
| Hand state machine: blind play, look, call, raise, compare, all-in | [`zjh/hand.rs`](../../server-integration/zjh/hand.rs) |
| Dealing: deck lock, commitment, player-seed exchange, proof | [`zjh/fairness.rs`](../../server-integration/zjh/fairness.rs) · [`pf_dealing.rs`](../../server-integration/pf_dealing.rs) |
| Deck proof for joker rooms | [`card_proofs.rs`](../../server-integration/card_proofs.rs) · [`mental-poker/src/card_proof.rs`](../../mental-poker/src/card_proof.rs) |
| Dealing proof format and verification | [`mental-poker/src/pf2_zjh.rs`](../../mental-poker/src/pf2_zjh.rs) · [`pf_verify`](../../mental-poker/src/bin/pf_verify.rs) |
| Table-bot decision code and self-play measurement | [`zjh-bots/`](../../server-integration/zjh-bots) |

Files under `server-integration/` are unmodified server source published for reading; they are not a standalone build. The room runtime, wallet and ledger code stay closed.

## Verify a hand yourself

Zha Jin Hua reuses the Hold'em encrypted-deck proof: three consecutive cards per seat, with the game, the hand and the seat roster hashed into the deck's context. The dealer process knows the cards; the proof shows that the hand came from the deck locked before it started.

```bash
cargo run -p mental-poker --bin pf_verify -- --hand bundle.json
```
